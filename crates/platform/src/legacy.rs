//! Contracts for handing a command to the legacy Python CLI, and the selection of its target
//! workspace and Python implementation.
//!
//! The target and its permission always come from the original working directory. A source
//! override changes only which implementation runs. Selection looks through the read-only
//! [`LegacyFiles`] port, so it cannot write configuration, synchronize or execute anything.

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "legacy setup preparation is not composed yet")
)]
mod venv;

#[cfg_attr(
    not(test),
    expect(dead_code, reason = "legacy setup preparation is not composed yet")
)]
mod uv;

use std::ffi::OsString;
use std::io;
use std::os::fd::BorrowedFd;
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use crate::process::ExecRequest;
use crate::selection::{ConfigFiles, HostFiles};

/// The compatibility flag's top-level key in `.winter/config.toml`.
const ENABLE_FLAG: &str = "enable-legacy-winter";
/// The legacy CLI directory, relative to a workspace or source override root.
const CLI_DIR: &str = "tools/winter-cli";
const CONFIG_FILE: &str = ".winter/config.toml";
const PROJECT_FILE: &str = "pyproject.toml";
const ENTRY_MODULE: &str = "src/winter_cli/cli.py";
const PROJECT_NAME: &str = "winter-cli";
const ENTRY_POINT: &str = "winter_cli.cli:cli";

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
    #[error(
        "legacy commands are not enabled in {}: set `{ENABLE_FLAG} = true` there, \
         or use `winter workspace <command>` for the modern CLI",
        file.display()
    )]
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

/// One synchronizer run.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "legacy setup preparation is not composed yet")
)]
pub(crate) struct SyncRun<'a> {
    /// The synchronizer, as [`Synchronizer::locate`] found it.
    pub(crate) executable: &'a Path,
    /// The canonical project directory to synchronize.
    pub(crate) selected_cli: &'a Path,
    pub(crate) cwd: &'a Path,
    /// The child's whole environment.
    pub(crate) env: Vec<(OsString, OsString)>,
    /// Receives both of the child's output streams.
    pub(crate) output: BorrowedFd<'a>,
}

/// Port: the dependency synchronizer for the legacy CLI's environment.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "legacy setup preparation is not composed yet")
)]
pub(crate) trait Synchronizer {
    /// Finds the synchronizer on the inherited `PATH`.
    fn locate(&mut self, inherited: &[(OsString, OsString)]) -> Result<PathBuf, LegacyError>;

    /// Runs it to completion. The child has been reaped when this returns.
    fn sync(&mut self, run: SyncRun<'_>) -> Result<(), LegacyError>;
}

/// What a path names once symlinks are followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathKind {
    File,
    Directory,
    Other,
}

/// Port: the lookups selection needs beyond reading files. Neither changes anything.
///
/// As with [`ConfigFiles::read`], I/O errors are returned unchanged and only
/// [`io::ErrorKind::NotFound`] means a path is absent.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no production caller is wired yet")
)]
pub(crate) trait LegacyFiles: ConfigFiles {
    fn kind(&self, path: &Path) -> io::Result<PathKind>;
    /// The absolute path with every symlink, `.` and `..` resolved.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
}

impl LegacyFiles for HostFiles {
    fn kind(&self, path: &Path) -> io::Result<PathKind> {
        let metadata = std::fs::metadata(path)?;
        Ok(if metadata.is_file() {
            PathKind::File
        } else if metadata.is_dir() {
            PathKind::Directory
        } else {
            PathKind::Other
        })
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }
}

/// How the target workspace may be used.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no production caller is wired yet")
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TargetKind {
    /// An existing workspace whose configuration enables legacy commands.
    Authorized,
    /// The temporary `init` target. `config` is created later, only if absent.
    Bootstrap { config: PathBuf },
}

/// The workspace a legacy command acts on.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no production caller is wired yet")
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LegacyTarget {
    pub(crate) root: PathBuf,
    /// The target's own `tools/winter-cli`, the legacy process's working directory.
    pub(crate) cli_dir: PathBuf,
    pub(crate) kind: TargetKind,
}

/// A validated target and implementation, before any setup effect.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no production caller is wired yet")
)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LegacySelection {
    pub(crate) target: LegacyTarget,
    /// The caller's original working directory.
    pub(crate) invocation_cwd: PathBuf,
    /// The canonical `tools/winter-cli` that supplies the Python implementation.
    pub(crate) selected_cli: PathBuf,
}

/// Selects the target workspace and Python implementation for `request` run from `cwd`.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no production caller is wired yet")
)]
pub(crate) fn select(
    request: &LegacyRequest,
    cwd: &Path,
    files: &impl LegacyFiles,
) -> Result<LegacySelection, LegacyError> {
    let target = match request.init_index {
        Some(_) => bootstrap_target(cwd, files)?,
        None => authorized_target(cwd, files)?,
    };
    let selected_cli = match &request.source_override {
        Some(supplied) => override_cli(supplied, cwd, files)?,
        None => target.cli_dir.clone(),
    };
    let selected_cli = files
        .canonicalize(&selected_cli)
        .map_err(|error| invalid_source(&selected_cli, error.to_string()))?;
    validate_source(&selected_cli, files)?;
    Ok(LegacySelection {
        target,
        invocation_cwd: cwd.to_path_buf(),
        selected_cli,
    })
}

fn bootstrap_target(cwd: &Path, files: &impl LegacyFiles) -> Result<LegacyTarget, LegacyError> {
    let config = cwd.join(CONFIG_FILE);
    target_at(cwd, TargetKind::Bootstrap { config }, files)
}

/// Finds the nearest workspace configuration and requires its flag. There is no fallback to an
/// outer workspace.
fn authorized_target(cwd: &Path, files: &impl LegacyFiles) -> Result<LegacyTarget, LegacyError> {
    for root in cwd.ancestors() {
        let file = root.join(CONFIG_FILE);
        let content = match read_file(&file, files) {
            Ok(content) => content,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => {
                let reason = error.to_string();
                return Err(LegacyError::InvalidConfig { file, reason });
            }
        };
        return match legacy_enabled(&content) {
            Ok(true) => target_at(root, TargetKind::Authorized, files),
            Ok(false) => Err(LegacyError::Disabled { file }),
            Err(reason) => Err(LegacyError::InvalidConfig { file, reason }),
        };
    }
    Err(LegacyError::NoWorkspace)
}

fn target_at(
    root: &Path,
    kind: TargetKind,
    files: &impl LegacyFiles,
) -> Result<LegacyTarget, LegacyError> {
    let cli_dir = root.join(CLI_DIR);
    // A failed lookup does not show the directory is absent, so it keeps its cause.
    match files.kind(&cli_dir) {
        Ok(PathKind::Directory) => {}
        Err(error)
            if !matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            return Err(invalid_source(&cli_dir, error.to_string()));
        }
        Ok(_) | Err(_) => return Err(LegacyError::MissingCli { dir: cli_dir }),
    }
    Ok(LegacyTarget {
        root: root.to_path_buf(),
        cli_dir,
        kind,
    })
}

/// The override's CLI directory. A relative override resolves against the original `cwd`.
fn override_cli(
    supplied: &Path,
    cwd: &Path,
    files: &impl LegacyFiles,
) -> Result<PathBuf, LegacyError> {
    let root = files
        .canonicalize(&cwd.join(supplied))
        .map_err(|error| invalid_source(supplied, error.to_string()))?;
    let cli_dir = root.join(CLI_DIR);
    let reason = match files.kind(&cli_dir) {
        Ok(PathKind::Directory) => return Ok(cli_dir),
        Ok(_) => "not a directory".to_string(),
        Err(error) => error.to_string(),
    };
    Err(invalid_source(supplied, format!("{CLI_DIR}: {reason}")))
}

/// Checks the project metadata and entry module without importing Python.
fn validate_source(cli_dir: &Path, files: &impl LegacyFiles) -> Result<(), LegacyError> {
    let project = cli_dir.join(PROJECT_FILE);
    let content =
        read_file(&project, files).map_err(|error| invalid_source(&project, error.to_string()))?;
    validate_project(&content).map_err(|reason| invalid_source(&project, reason))?;
    let entry = cli_dir.join(ENTRY_MODULE);
    read_file(&entry, files).map_err(|error| invalid_source(&entry, error.to_string()))?;
    Ok(())
}

/// Reads a regular file. Anything else is refused unread, because reading a pipe can block.
fn read_file(path: &Path, files: &impl LegacyFiles) -> io::Result<Vec<u8>> {
    if files.kind(path)? != PathKind::File {
        return Err(io::Error::other("not a regular file"));
    }
    files.read(path)
}

fn invalid_source(path: &Path, reason: String) -> LegacyError {
    LegacyError::InvalidSource {
        path: path.to_path_buf(),
        reason,
    }
}

fn table(content: &[u8]) -> Result<toml::Table, String> {
    let text = std::str::from_utf8(content).map_err(|error| error.to_string())?;
    text.parse()
        .map_err(|error: toml::de::Error| error.to_string())
}

/// Whether workspace configuration permits legacy commands. A missing flag does not.
fn legacy_enabled(config: &[u8]) -> Result<bool, String> {
    match table(config)?.get(ENABLE_FLAG) {
        None => Ok(false),
        Some(toml::Value::Boolean(enabled)) => Ok(*enabled),
        Some(_) => Err(format!("`{ENABLE_FLAG}` must be a boolean")),
    }
}

/// Requires `pyproject.toml` to describe the legacy CLI and its script entry point.
fn validate_project(pyproject: &[u8]) -> Result<(), String> {
    let table = table(pyproject)?;
    let project = table.get("project");
    let name = project.and_then(|project| project.get("name"));
    if name.and_then(toml::Value::as_str) != Some(PROJECT_NAME) {
        return Err(format!("`project.name` must be \"{PROJECT_NAME}\""));
    }
    let script = project
        .and_then(|project| project.get("scripts"))
        .and_then(|scripts| scripts.get("winter"));
    if script.and_then(toml::Value::as_str) != Some(ENTRY_POINT) {
        return Err(format!(
            "`project.scripts.winter` must be \"{ENTRY_POINT}\""
        ));
    }
    Ok(())
}

/// An in-memory filesystem that controls every path up to `/`. It has no symlinks.
#[cfg(test)]
mod fake {
    use std::collections::BTreeMap;
    use std::path::Component;

    use super::*;

    enum Entry {
        File(Vec<u8>),
        Directory,
    }

    #[derive(Default)]
    pub(super) struct FakeFiles {
        entries: BTreeMap<PathBuf, Entry>,
        lookup_errors: BTreeMap<PathBuf, io::ErrorKind>,
        read_errors: BTreeMap<PathBuf, io::ErrorKind>,
    }

    fn normalize(path: &Path) -> PathBuf {
        let mut normal = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    normal.pop();
                }
                other => normal.push(other),
            }
        }
        normal
    }

    impl FakeFiles {
        /// Adds a directory and its ancestors.
        pub(super) fn dir(&mut self, path: impl AsRef<Path>) -> &mut Self {
            for ancestor in normalize(path.as_ref()).ancestors() {
                self.entries
                    .insert(ancestor.to_path_buf(), Entry::Directory);
            }
            self
        }

        /// Adds or replaces a file, creating its ancestors.
        pub(super) fn file(
            &mut self,
            path: impl AsRef<Path>,
            content: impl AsRef<[u8]>,
        ) -> &mut Self {
            let path = normalize(path.as_ref());
            if let Some(parent) = path.parent() {
                self.dir(parent);
            }
            self.entries
                .insert(path, Entry::File(content.as_ref().to_vec()));
            self
        }

        pub(super) fn remove(&mut self, path: impl AsRef<Path>) -> &mut Self {
            self.entries.remove(&normalize(path.as_ref()));
            self
        }

        pub(super) fn fail_lookup(
            &mut self,
            path: impl AsRef<Path>,
            kind: io::ErrorKind,
        ) -> &mut Self {
            self.lookup_errors.insert(normalize(path.as_ref()), kind);
            self
        }

        pub(super) fn fail_read(
            &mut self,
            path: impl AsRef<Path>,
            kind: io::ErrorKind,
        ) -> &mut Self {
            self.read_errors.insert(normalize(path.as_ref()), kind);
            self
        }

        fn lookup(&self, path: &Path) -> io::Result<&Entry> {
            let path = normalize(path);
            if let Some(kind) = self.lookup_errors.get(&path) {
                return Err((*kind).into());
            }
            if let Some(entry) = self.entries.get(&path) {
                return Ok(entry);
            }
            let below_file = path
                .ancestors()
                .skip(1)
                .any(|ancestor| matches!(self.entries.get(ancestor), Some(Entry::File(_))));
            Err(if below_file {
                io::ErrorKind::NotADirectory.into()
            } else {
                io::ErrorKind::NotFound.into()
            })
        }
    }

    impl ConfigFiles for FakeFiles {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            if let Some(kind) = self.read_errors.get(&normalize(path)) {
                return Err((*kind).into());
            }
            match self.lookup(path)? {
                Entry::File(content) => Ok(content.clone()),
                Entry::Directory => Err(io::ErrorKind::IsADirectory.into()),
            }
        }
    }

    impl LegacyFiles for FakeFiles {
        fn kind(&self, path: &Path) -> io::Result<PathKind> {
            Ok(match self.lookup(path)? {
                Entry::File(_) => PathKind::File,
                Entry::Directory => PathKind::Directory,
            })
        }

        fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
            self.lookup(path)?;
            Ok(normalize(path))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs::{self, Permissions};
    use std::os::unix::ffi::OsStringExt;
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::fake::FakeFiles;
    use super::*;

    const ENABLED: &str = "enable-legacy-winter = true\n";
    const PROJECT: &str =
        "[project]\nname = \"winter-cli\"\n[project.scripts]\nwinter = \"winter_cli.cli:cli\"\n";
    const BAD_PROJECTS: [&[u8]; 8] = [
        b"[project",
        b"\xff",
        b"",
        b"project = 1\n",
        b"[project]\nname = \"other\"\n[project.scripts]\nwinter = \"winter_cli.cli:cli\"\n",
        b"[project]\nname = \"winter-cli\"\n",
        b"[project]\nname = \"winter-cli\"\n[project.scripts]\nwinter = \"winter_cli:main\"\n",
        b"[project]\nname = \"winter-cli\"\n[project.scripts]\nother = \"winter_cli.cli:cli\"\n",
    ];

    fn ordinary(source_override: Option<&Path>) -> LegacyRequest {
        LegacyRequest {
            args: vec![OsString::from("ws")],
            source_override: source_override.map(Path::to_path_buf),
            init_index: None,
        }
    }

    fn init(source_override: Option<&Path>) -> LegacyRequest {
        LegacyRequest {
            args: vec![OsString::from("init")],
            init_index: Some(0),
            ..ordinary(source_override)
        }
    }

    fn add_source(fs: &mut FakeFiles, root: impl AsRef<Path>) {
        let cli = root.as_ref().join(CLI_DIR);
        fs.file(cli.join(PROJECT_FILE), PROJECT)
            .file(cli.join(ENTRY_MODULE), "");
    }

    /// An enabled workspace with a valid CLI at `/outer/ws`.
    fn workspace() -> FakeFiles {
        let mut fs = FakeFiles::default();
        add_source(&mut fs, "/outer/ws");
        fs.file("/outer/ws/.winter/config.toml", ENABLED)
            .dir("/outer/ws/a/b");
        fs
    }

    fn run(fs: &FakeFiles, cwd: &str) -> Result<LegacySelection, LegacyError> {
        select(&ordinary(None), Path::new(cwd), fs)
    }

    #[test]
    fn flag_values() {
        assert_eq!(legacy_enabled(ENABLED.as_bytes()), Ok(true));
        assert_eq!(legacy_enabled(b"enable-legacy-winter = false"), Ok(false));
        assert_eq!(legacy_enabled(b""), Ok(false));
        // Only the top-level key counts.
        assert_eq!(
            legacy_enabled(b"[versions]\nenable-legacy-winter = true"),
            Ok(false)
        );
        for bad in [
            &b"enable-legacy-winter = \"true\""[..],
            b"enable-legacy-winter = 1",
            b"[enable-legacy-winter]",
            b"enable-legacy-winter = ",
            b"\xff",
        ] {
            assert!(legacy_enabled(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn project_metadata() {
        assert_eq!(validate_project(PROJECT.as_bytes()), Ok(()));
        for bad in BAD_PROJECTS {
            assert!(validate_project(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn enabled_workspace_is_found_from_a_descendant() {
        assert_eq!(
            run(&workspace(), "/outer/ws/a/b").unwrap(),
            LegacySelection {
                target: LegacyTarget {
                    root: "/outer/ws".into(),
                    cli_dir: "/outer/ws/tools/winter-cli".into(),
                    kind: TargetKind::Authorized,
                },
                invocation_cwd: "/outer/ws/a/b".into(),
                selected_cli: "/outer/ws/tools/winter-cli".into(),
            }
        );
    }

    #[test]
    fn no_configuration_up_to_the_root_is_no_workspace() {
        let mut fs = FakeFiles::default();
        add_source(&mut fs, "/ws");
        assert!(matches!(run(&fs, "/ws"), Err(LegacyError::NoWorkspace)));
    }

    #[test]
    fn disabled_nearest_workspace_never_falls_back_to_an_outer_one() {
        for config in ["", "enable-legacy-winter = false", "[versions]"] {
            let mut fs = workspace();
            fs.file("/outer/.winter/config.toml", ENABLED)
                .file("/outer/ws/.winter/config.toml", config);
            add_source(&mut fs, "/outer");
            let error = run(&fs, "/outer/ws/a").unwrap_err();
            assert!(
                matches!(&error, LegacyError::Disabled { file }
                    if file == Path::new("/outer/ws/.winter/config.toml")),
                "{error:?}"
            );
        }
    }

    #[test]
    fn disabled_message_names_the_flag_and_the_modern_entry_point() {
        let error = LegacyError::Disabled {
            file: "/ws/.winter/config.toml".into(),
        };
        assert_eq!(
            error.to_string(),
            "legacy commands are not enabled in /ws/.winter/config.toml: set \
             `enable-legacy-winter = true` there, or use `winter workspace <command>` \
             for the modern CLI"
        );
    }

    #[test]
    fn unusable_nearest_configuration_is_invalid_without_fallback() {
        let config = Path::new("/outer/ws/a/.winter/config.toml");
        type Break = fn(&mut FakeFiles, &Path);
        let cases: [Break; 7] = [
            |fs, config| {
                fs.file(config.parent().unwrap(), "");
            },
            |fs, config| {
                fs.file(config, "enable-legacy-winter = ");
            },
            |fs, config| {
                fs.file(config, "enable-legacy-winter = \"yes\"");
            },
            |fs, config| {
                fs.dir(config);
            },
            |fs, config| {
                fs.fail_lookup(config, io::ErrorKind::PermissionDenied);
            },
            |fs, config| {
                fs.fail_lookup(config, io::ErrorKind::NotADirectory);
            },
            |fs, config| {
                fs.file(config, ENABLED)
                    .fail_read(config, io::ErrorKind::PermissionDenied);
            },
        ];
        for (case, break_config) in cases.into_iter().enumerate() {
            let mut fs = workspace();
            break_config(&mut fs, config);
            let error = run(&fs, "/outer/ws/a/b").unwrap_err();
            assert!(
                matches!(&error, LegacyError::InvalidConfig { file, .. } if file == config),
                "case {case}: {error:?}"
            );
        }
    }

    #[test]
    fn target_without_a_cli_directory_is_missing_cli() {
        let mut fs = FakeFiles::default();
        fs.file("/ws/.winter/config.toml", ENABLED);
        let missing = |fs: &FakeFiles| {
            matches!(run(fs, "/ws"), Err(LegacyError::MissingCli { dir })
                if dir == Path::new("/ws/tools/winter-cli"))
        };
        assert!(missing(&fs));
        fs.file("/ws/tools/winter-cli", "");
        assert!(missing(&fs));
        fs.remove("/ws/tools/winter-cli").file("/ws/tools", "");
        assert!(missing(&fs));
        fs.dir("/ws/tools");
        // A valid override does not stand in for the target's directory.
        add_source(&mut fs, "/other");
        assert!(matches!(
            select(&ordinary(Some(Path::new("/other"))), Path::new("/ws"), &fs),
            Err(LegacyError::MissingCli { .. })
        ));
    }

    #[test]
    fn failed_target_cli_lookup_keeps_its_cause() {
        for request in [ordinary(None), init(None)] {
            let mut fs = workspace();
            fs.fail_lookup(
                "/outer/ws/tools/winter-cli",
                io::ErrorKind::PermissionDenied,
            );
            let error = select(&request, Path::new("/outer/ws"), &fs).unwrap_err();
            assert!(
                matches!(&error, LegacyError::InvalidSource { path, reason }
                    if path == Path::new("/outer/ws/tools/winter-cli")
                        && reason.contains("permission denied")),
                "{error:?}"
            );
        }
    }

    #[test]
    fn override_changes_only_the_source() {
        let mut fs = workspace();
        add_source(&mut fs, "/outer/impl");
        // The source tree's configuration is never consulted.
        fs.file("/outer/impl/.winter/config.toml", "not toml [");
        let baseline = run(&fs, "/outer/ws/a").unwrap();
        for supplied in ["/outer/impl", "../../impl"] {
            let selection = select(
                &ordinary(Some(Path::new(supplied))),
                Path::new("/outer/ws/a"),
                &fs,
            )
            .unwrap();
            assert_eq!(selection.target, baseline.target);
            assert_eq!(selection.invocation_cwd, baseline.invocation_cwd);
            assert_eq!(
                selection.selected_cli,
                Path::new("/outer/impl/tools/winter-cli")
            );
        }
    }

    #[test]
    fn non_utf8_override_stays_native() {
        let mut fs = workspace();
        let name = PathBuf::from(OsString::from_vec(b"impl \xff".to_vec()));
        let root = Path::new("/outer/ws").join(&name);
        add_source(&mut fs, &root);
        let selection = select(&ordinary(Some(&name)), Path::new("/outer/ws"), &fs).unwrap();
        assert_eq!(selection.selected_cli, root.join(CLI_DIR));
    }

    #[test]
    fn enabled_source_never_authorizes_a_disabled_target() {
        let mut fs = workspace();
        add_source(&mut fs, "/impl");
        fs.file("/impl/.winter/config.toml", ENABLED)
            .file("/outer/ws/.winter/config.toml", "");
        let request = ordinary(Some(Path::new("/impl")));
        assert!(matches!(
            select(&request, Path::new("/outer/ws"), &fs),
            Err(LegacyError::Disabled { .. })
        ));
    }

    #[test]
    fn unusable_override_reports_the_supplied_path_without_fallback() {
        let mut fs = workspace();
        fs.dir("/outer/ws/empty")
            .file("/outer/ws/flat/tools/winter-cli", "");
        for supplied in ["missing", "empty", "flat"] {
            let request = ordinary(Some(Path::new(supplied)));
            let error = select(&request, Path::new("/outer/ws"), &fs).unwrap_err();
            assert!(
                matches!(&error, LegacyError::InvalidSource { path, .. }
                    if path == Path::new(supplied)),
                "{supplied}: {error:?}"
            );
        }
    }

    #[test]
    fn unusable_metadata_or_entry_module_names_the_offending_path() {
        let cli = Path::new("/outer/ws/tools/winter-cli");
        for name in [PROJECT_FILE, ENTRY_MODULE] {
            let path = cli.join(name);
            type Break = fn(&mut FakeFiles, &Path);
            let cases: [Break; 4] = [
                |fs, path| {
                    fs.remove(path);
                },
                |fs, path| {
                    fs.dir(path);
                },
                |fs, path| {
                    fs.fail_lookup(path, io::ErrorKind::PermissionDenied);
                },
                |fs, path| {
                    fs.fail_read(path, io::ErrorKind::PermissionDenied);
                },
            ];
            for (case, break_file) in cases.into_iter().enumerate() {
                let mut fs = workspace();
                break_file(&mut fs, &path);
                let error = run(&fs, "/outer/ws").unwrap_err();
                assert!(
                    matches!(&error, LegacyError::InvalidSource { path: at, .. } if *at == path),
                    "{name} case {case}: {error:?}"
                );
            }
        }
    }

    #[test]
    fn override_lookup_failure_is_invalid_source_with_its_cause() {
        for failing in ["/impl", "/impl/tools/winter-cli"] {
            let mut fs = workspace();
            add_source(&mut fs, "/impl");
            fs.fail_lookup(failing, io::ErrorKind::PermissionDenied);
            let request = ordinary(Some(Path::new("/impl")));
            let error = select(&request, Path::new("/outer/ws"), &fs).unwrap_err();
            assert!(
                matches!(&error, LegacyError::InvalidSource { path, reason }
                    if path == Path::new("/impl") && reason.contains("permission denied")),
                "{failing}: {error:?}"
            );
        }
    }

    #[test]
    fn bootstrap_takes_cwd_without_reading_any_configuration() {
        let mut fs = FakeFiles::default();
        add_source(&mut fs, "/ws");
        let expected = LegacySelection {
            target: LegacyTarget {
                root: "/ws".into(),
                cli_dir: "/ws/tools/winter-cli".into(),
                kind: TargetKind::Bootstrap {
                    config: "/ws/.winter/config.toml".into(),
                },
            },
            invocation_cwd: "/ws".into(),
            selected_cli: "/ws/tools/winter-cli".into(),
        };
        let bootstrap = |fs: &FakeFiles| select(&init(None), Path::new("/ws"), fs).unwrap();
        assert_eq!(bootstrap(&fs), expected);
        fs.file("/ws/.winter/config.toml", "enable-legacy-winter = [");
        assert_eq!(bootstrap(&fs), expected);
    }

    #[test]
    fn bootstrap_ignores_ancestors() {
        let fs = workspace();
        assert!(matches!(
            select(&init(None), Path::new("/outer/ws/a"), &fs),
            Err(LegacyError::MissingCli { dir })
                if dir == Path::new("/outer/ws/a/tools/winter-cli")
        ));
    }

    #[test]
    fn bootstrap_override_selects_source_but_not_destination() {
        let mut fs = FakeFiles::default();
        fs.dir("/ws/tools/winter-cli");
        assert!(matches!(
            select(&init(None), Path::new("/ws"), &fs),
            Err(LegacyError::InvalidSource { .. })
        ));
        add_source(&mut fs, "/impl");
        let request = init(Some(Path::new("/impl")));
        let selection = select(&request, Path::new("/ws"), &fs).unwrap();
        assert_eq!(selection.target.root, Path::new("/ws"));
        assert_eq!(selection.selected_cli, Path::new("/impl/tools/winter-cli"));
    }

    fn write(path: &Path, content: impl AsRef<[u8]>) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    fn write_source(root: &Path) {
        let cli = root.join(CLI_DIR);
        write(&cli.join(PROJECT_FILE), PROJECT);
        write(&cli.join(ENTRY_MODULE), "");
    }

    /// A venv that would need no synchronization.
    fn write_warm_venv(root: &Path) {
        let venv = root.join(CLI_DIR).join(".venv");
        write(&venv.join("bin/winter"), "#!/bin/sh\n");
        fs::set_permissions(venv.join("bin/winter"), Permissions::from_mode(0o700)).unwrap();
        write(&venv.join(".winter-sync-stamp"), "winter-sync-v1\n00\n");
    }

    /// A temporary tree holding an enabled workspace at `ws`, and its canonical root.
    fn host_workspace() -> (tempfile::TempDir, PathBuf) {
        let tree = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tree.path()).unwrap();
        write_source(&root.join("ws"));
        write(&root.join("ws/.winter/config.toml"), ENABLED);
        (tree, root)
    }

    /// Every path below `root`, with each file's bytes.
    fn snapshot(root: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut entries = BTreeMap::new();
        let mut pending = vec![root.to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                let kind = fs::symlink_metadata(&path).unwrap().file_type();
                let content = kind.is_file().then(|| fs::read(&path).unwrap());
                if kind.is_dir() {
                    pending.push(path.clone());
                }
                entries.insert(path, content);
            }
        }
        entries
    }

    #[test]
    fn host_override_trees_resolve_to_their_canonical_cli() {
        let (_tree, root) = host_workspace();
        // macOS filesystems reject names that are not valid UTF-8.
        let raw: &[u8] = if cfg!(target_os = "macos") {
            b"raw"
        } else {
            b"raw-\xff"
        };
        let raw = OsString::from_vec(raw.to_vec());
        for name in [OsString::from("impl"), OsString::from("with space"), raw] {
            write_source(&root.join(&name));
            symlink(&name, root.join("link")).unwrap();
            let relative = Path::new("..").join(&name);
            for supplied in [root.join(&name), relative, root.join("link")] {
                let request = ordinary(Some(&supplied));
                let selection = select(&request, &root.join("ws"), &HostFiles).unwrap();
                assert_eq!(selection.target.root, root.join("ws"));
                assert_eq!(selection.target.cli_dir, root.join("ws").join(CLI_DIR));
                assert_eq!(selection.selected_cli, root.join(&name).join(CLI_DIR));
            }
            fs::remove_file(root.join("link")).unwrap();
        }
    }

    #[test]
    fn host_symlinked_cli_directory_is_canonicalized() {
        let (_tree, root) = host_workspace();
        write_source(&root.join("impl"));
        let cli = root.join("ws").join(CLI_DIR);
        fs::remove_dir_all(&cli).unwrap();
        symlink(root.join("impl").join(CLI_DIR), &cli).unwrap();
        let selection = select(&ordinary(None), &root.join("ws"), &HostFiles).unwrap();
        assert_eq!(selection.target.cli_dir, cli);
        assert_eq!(selection.selected_cli, root.join("impl").join(CLI_DIR));
    }

    #[test]
    fn host_invalid_source_changes_nothing_despite_a_warm_venv() {
        type Break = Box<dyn Fn(&Path)>;
        let mut cases: Vec<Break> = vec![
            Box::new(|cli| fs::remove_file(cli.join(PROJECT_FILE)).unwrap()),
            Box::new(|cli| fs::remove_file(cli.join(ENTRY_MODULE)).unwrap()),
            Box::new(|cli| {
                fs::remove_file(cli.join(ENTRY_MODULE)).unwrap();
                fs::create_dir(cli.join(ENTRY_MODULE)).unwrap();
            }),
        ];
        for bad in BAD_PROJECTS {
            cases.push(Box::new(move |cli| {
                fs::write(cli.join(PROJECT_FILE), bad).unwrap()
            }));
        }
        for (case, break_source) in cases.iter().enumerate() {
            // Only the selected tree is broken, so a fallback to the other one would succeed.
            for overridden in [false, true] {
                let (_tree, root) = host_workspace();
                let target = root.join("ws");
                let implementation = root.join("impl");
                write_source(&implementation);
                write_warm_venv(&target);
                write_warm_venv(&implementation);
                let (selected, request) = if overridden {
                    (&implementation, ordinary(Some(&implementation)))
                } else {
                    (&target, ordinary(None))
                };
                let cli = selected.join(CLI_DIR);
                break_source(&cli);
                let before = snapshot(&root);
                let result = select(&request, &target, &HostFiles);
                assert!(
                    matches!(&result, Err(LegacyError::InvalidSource { path, .. })
                        if path.starts_with(&cli)),
                    "case {case}, override {overridden}: {result:?}"
                );
                assert_eq!(snapshot(&root), before, "case {case}");
            }
        }
    }

    #[test]
    fn host_special_files_are_refused() {
        let config = Path::new(CONFIG_FILE).to_path_buf();
        let project = Path::new(CLI_DIR).join(PROJECT_FILE);
        let entry = Path::new(CLI_DIR).join(ENTRY_MODULE);
        for name in [config, project, entry] {
            let (_tree, root) = host_workspace();
            let target = root.join("ws");
            let path = target.join(&name);
            fs::remove_file(&path).unwrap();
            symlink("/dev/null", &path).unwrap();
            let error = select(&ordinary(None), &target, &HostFiles).unwrap_err();
            let reason = match &error {
                LegacyError::InvalidConfig { file, reason } if *file == path => reason,
                LegacyError::InvalidSource { path: at, reason } if *at == path => reason,
                other => panic!("{name:?}: {other:?}"),
            };
            assert_eq!(reason, "not a regular file", "{name:?}");
        }
    }

    #[test]
    fn host_unreadable_files_fail_explicitly() {
        let config = Path::new(CONFIG_FILE).to_path_buf();
        let project = Path::new(CLI_DIR).join(PROJECT_FILE);
        let entry = Path::new(CLI_DIR).join(ENTRY_MODULE);
        for name in [config, project, entry] {
            let (_tree, root) = host_workspace();
            let target = root.join("ws");
            write_warm_venv(&target);
            let path = target.join(&name);
            let before = snapshot(&root);
            fs::set_permissions(&path, Permissions::from_mode(0o000)).unwrap();
            // A privileged user bypasses permissions, so there is nothing to observe.
            let denied = fs::read(&path).is_err();
            let result = select(&ordinary(None), &target, &HostFiles);
            fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
            if denied {
                match result {
                    Err(LegacyError::InvalidConfig { file, .. }) => assert_eq!(file, path),
                    Err(LegacyError::InvalidSource { path: at, .. }) => assert_eq!(at, path),
                    other => panic!("{name:?}: {other:?}"),
                }
            }
            assert_eq!(snapshot(&root), before);
        }
    }

    #[test]
    fn host_bootstrap_failures_create_nothing() {
        let tree = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tree.path()).unwrap();
        write_source(&root);
        let nested = root.join("nested");
        fs::create_dir(&nested).unwrap();
        let before = snapshot(&root);
        // Ancestor-only eligibility.
        assert!(matches!(
            select(&init(None), &nested, &HostFiles),
            Err(LegacyError::MissingCli { .. })
        ));
        assert_eq!(snapshot(&root), before);
        // An empty CLI directory.
        fs::create_dir_all(nested.join(CLI_DIR)).unwrap();
        let before = snapshot(&root);
        assert!(matches!(
            select(&init(None), &nested, &HostFiles),
            Err(LegacyError::InvalidSource { .. })
        ));
        assert_eq!(snapshot(&root), before);
        // A valid target needs no configuration, and selection does not create one.
        let selection = select(&init(None), &root, &HostFiles).unwrap();
        assert_eq!(selection.target.root, root);
        assert!(!root.join(".winter").exists());
    }

    fn kind_of(result: io::Result<impl std::fmt::Debug>) -> io::ErrorKind {
        result.unwrap_err().kind()
    }

    #[test]
    fn host_follows_symlinks_and_reads_whole_files() {
        let tree = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tree.path()).unwrap();
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/file"), b"a\0\xff").unwrap();
        symlink("dir/file", root.join("to-file")).unwrap();
        symlink("dir", root.join("to-dir")).unwrap();

        let host = HostFiles;
        assert_eq!(host.kind(&root.join("to-file")).unwrap(), PathKind::File);
        assert_eq!(
            host.kind(&root.join("to-dir")).unwrap(),
            PathKind::Directory
        );
        assert_eq!(host.kind(Path::new("/dev/null")).unwrap(), PathKind::Other);
        assert_eq!(host.read(&root.join("to-file")).unwrap(), b"a\0\xff");
        assert_eq!(
            host.canonicalize(&root.join("to-dir/./file")).unwrap(),
            root.join("dir/file")
        );
    }

    #[test]
    fn host_distinguishes_absent_from_other_failures() {
        let tree = tempfile::tempdir().unwrap();
        let file = tree.path().join("file");
        fs::write(&file, b"").unwrap();
        symlink("nowhere", tree.path().join("dangling")).unwrap();

        let host = HostFiles;
        for absent in ["missing", "missing/child", "dangling"] {
            let path = tree.path().join(absent);
            assert_eq!(kind_of(host.kind(&path)), io::ErrorKind::NotFound);
            assert_eq!(kind_of(host.read(&path)), io::ErrorKind::NotFound);
            assert_eq!(kind_of(host.canonicalize(&path)), io::ErrorKind::NotFound);
        }
        let below_file = file.join("child");
        assert_eq!(
            kind_of(host.kind(&below_file)),
            io::ErrorKind::NotADirectory
        );
        assert_eq!(
            kind_of(host.read(&below_file)),
            io::ErrorKind::NotADirectory
        );
        assert_eq!(
            kind_of(host.canonicalize(&below_file)),
            io::ErrorKind::NotADirectory
        );
    }

    #[test]
    fn fake_distinguishes_absent_from_below_a_file_as_the_host_does() {
        let mut fake = FakeFiles::default();
        fake.file("/root/file", "");
        for (path, expected) in [
            ("/root/missing", io::ErrorKind::NotFound),
            ("/root/missing/child", io::ErrorKind::NotFound),
            ("/root/file/child", io::ErrorKind::NotADirectory),
            ("/root/file/child/deeper", io::ErrorKind::NotADirectory),
        ] {
            let path = Path::new(path);
            assert_eq!(kind_of(fake.kind(path)), expected, "{path:?}");
            assert_eq!(kind_of(fake.read(path)), expected, "{path:?}");
            assert_eq!(kind_of(fake.canonicalize(path)), expected, "{path:?}");
        }
    }

    /// Restores a directory's mode on drop, so a failed assertion cannot leave it unremovable.
    struct Locked<'a>(&'a Path);

    impl<'a> Locked<'a> {
        fn new(dir: &'a Path) -> Self {
            fs::set_permissions(dir, Permissions::from_mode(0o000)).unwrap();
            Self(dir)
        }
    }

    impl Drop for Locked<'_> {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.0, Permissions::from_mode(0o700));
        }
    }

    #[test]
    fn host_reports_permission_denial_unchanged() {
        let tree = tempfile::tempdir().unwrap();
        let locked = tree.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("file"), b"").unwrap();
        let _restore = Locked::new(&locked);
        // A privileged user bypasses permissions, so there is nothing to observe.
        let denied = fs::metadata(locked.join("file")).is_err();
        if denied {
            let host = HostFiles;
            let path = locked.join("file");
            assert_eq!(kind_of(host.kind(&path)), io::ErrorKind::PermissionDenied);
            assert_eq!(kind_of(host.read(&path)), io::ErrorKind::PermissionDenied);
            assert_eq!(
                kind_of(host.canonicalize(&path)),
                io::ErrorKind::PermissionDenied
            );
        }
    }
}
