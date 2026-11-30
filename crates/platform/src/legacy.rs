//! The handoff of a command to the legacy Python CLI: selecting its target workspace and
//! Python implementation, preparing that implementation's environment and describing the
//! process to replace the launcher with.
//!
//! The target and its permission always come from the original working directory. A source
//! override changes only which implementation runs. Selection looks through the read-only
//! [`LegacyFiles`] port, so it cannot write configuration, synchronize or execute anything.
//!
//! A stale venv is synchronized once, through the [`Synchronizer`] port, under the exclusive
//! lease, and the handoff keeps a shared one. Changing between the two releases the lease, so
//! the venv is observed again afterwards: one that changed meanwhile is `Busy`, never a second
//! attempt.

mod bootstrap;
mod uv;
mod venv;

#[cfg(test)]
mod test_gate;

use std::convert::Infallible;
use std::ffi::{OsStr, OsString};
use std::io;
use std::os::fd::{AsFd, BorrowedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::ExitStatus;

use crate::process::{ExecRequest, Process};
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
pub(crate) trait Synchronizer {
    /// Finds the synchronizer on the inherited `PATH`.
    fn locate(&mut self, inherited: &[(OsString, OsString)]) -> Result<PathBuf, LegacyError>;

    /// Runs it to completion. The child has been reaped when this returns.
    fn sync(&mut self, run: SyncRun<'_>) -> Result<(), LegacyError>;
}

/// [`LegacySetup`] on the host: its filesystem, `uv` from the inherited `PATH`, and the
/// synchronizer's output on the launcher's standard error.
#[derive(Debug, Default)]
pub struct HostLegacySetup;

impl LegacySetup for HostLegacySetup {
    fn prepare(
        &mut self,
        request: LegacyRequest,
        env: &LegacyEnv,
    ) -> Result<ExecRequest, LegacyError> {
        prepare_launch(
            request,
            env,
            &HostFiles,
            &mut uv::UvSynchronizer::default(),
            io::stderr().as_fd(),
        )
    }
}

/// Prepares the legacy CLI through `setup` and replaces the process with it. Returns only on
/// failure.
pub fn run_legacy(
    request: LegacyRequest,
    env: &LegacyEnv,
    setup: &mut dyn LegacySetup,
    process: &mut dyn Process,
) -> Result<Infallible, LegacyError> {
    let exec = setup.prepare(request, env)?;
    let executable = exec.executable.clone();
    process
        .replace(exec)
        .map_err(|source| LegacyError::Replacement { executable, source })
}

/// Validates the selection, readies the selected source's venv and describes the handoff. The
/// returned request owns the shared venv lease.
fn prepare_launch(
    request: LegacyRequest,
    env: &LegacyEnv,
    files: &impl LegacyFiles,
    synchronizer: &mut impl Synchronizer,
    output: BorrowedFd<'_>,
) -> Result<ExecRequest, LegacyError> {
    check_init_index(&request, &env.cwd)?;
    let selection = select(&request, &env.cwd, files)?;
    let destination = venv::Destination::resolve(&selection.selected_cli, &env.inherited)?;
    let venv = destination.venv.clone();
    let executable = destination.entrypoint();
    let lease = match destination.open()?.shared()? {
        venv::Shared::Warm(lease) => lease,
        venv::Shared::Stale(lease) => synchronize_stale(
            lease.release()?,
            &selection,
            &venv,
            env,
            synchronizer,
            output,
        )?
        .shared()?,
    };
    if let TargetKind::Bootstrap { config } = &selection.target.kind {
        bootstrap::create_config(config)?;
    }
    let setup = setup_env(&env.inherited, &selection.invocation_cwd, &env.launch_time);
    Ok(ExecRequest {
        executable,
        args: legacy_args(request.args, request.init_index),
        cwd: Some(selection.target.cli_dir),
        env: exec_env(setup, &venv),
        inherited_fds: vec![lease.into_fd()],
    })
}

/// The stale path: synchronizes under the exclusive lease, unless another holder did so while
/// no lease was held. A failure drops the lease only after the synchronizer has returned.
fn synchronize_stale(
    upgrading: venv::Upgrading,
    selection: &LegacySelection,
    venv: &Path,
    env: &LegacyEnv,
    synchronizer: &mut impl Synchronizer,
    output: BorrowedFd<'_>,
) -> Result<venv::Downgrading, LegacyError> {
    let (exclusive, observed) = upgrading.exclusive()?;
    if observed == venv::Freshness::Warm {
        return exclusive.release();
    }
    // Located before invalidation, so a missing synchronizer leaves the stamp as it was.
    let executable = synchronizer.locate(&env.inherited)?;
    let invalidated = exclusive.invalidate()?;
    let setup = setup_env(&env.inherited, &selection.invocation_cwd, &env.launch_time);
    synchronizer.sync(SyncRun {
        executable: &executable,
        selected_cli: &selection.selected_cli,
        cwd: &selection.target.cli_dir,
        env: sync_env(setup, venv),
        output,
    })?;
    invalidated.publish()?.release()
}

/// Refuses an `init_index` that does not name an `init` argument.
fn check_init_index(request: &LegacyRequest, cwd: &Path) -> Result<(), LegacyError> {
    match request.init_index {
        Some(index) if request.args.get(index).is_none_or(|token| token != "init") => {
            Err(LegacyError::Setup {
                path: cwd.to_path_buf(),
                source: io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "the init index does not name an `init` argument",
                ),
            })
        }
        _ => Ok(()),
    }
}

/// The arguments for the legacy CLI: the `init` token becomes `ws init`.
fn legacy_args(mut args: Vec<OsString>, init_index: Option<usize>) -> Vec<OsString> {
    if let Some(index) = init_index {
        args.insert(index, "ws".into());
    }
    args
}

/// Replaces every entry named `key` with at most one holding `value`.
fn set_variable(env: &mut Vec<(OsString, OsString)>, key: &str, value: Option<OsString>) {
    env.retain(|(name, _)| name != key);
    env.extend(value.map(|value| (OsString::from(key), value)));
}

/// The environment shared by synchronization and the handoff.
fn setup_env(
    inherited: &[(OsString, OsString)],
    invocation_cwd: &Path,
    launch_time: &OsStr,
) -> Vec<(OsString, OsString)> {
    let mut env = inherited.to_vec();
    set_variable(&mut env, "WINTER_INVOKED_AS", None);
    let cwd = invocation_cwd.as_os_str().to_os_string();
    set_variable(&mut env, "WINTER_INVOCATION_CWD", Some(cwd));
    set_variable(
        &mut env,
        "WINTER_LAUNCH_TIME",
        Some(launch_time.to_os_string()),
    );
    env
}

/// The synchronizer's environment: it must act on the leased venv.
fn sync_env(mut setup: Vec<(OsString, OsString)>, venv: &Path) -> Vec<(OsString, OsString)> {
    let venv = venv.as_os_str().to_os_string();
    set_variable(&mut setup, "UV_PROJECT_ENVIRONMENT", Some(venv));
    setup
}

/// The legacy CLI's environment: the venv activated.
fn exec_env(mut setup: Vec<(OsString, OsString)>, venv: &Path) -> Vec<(OsString, OsString)> {
    let mut path = venv.join("bin").into_os_string().into_vec();
    // The first entry is the one a lookup would see. An empty one adds no empty element,
    // which would put the working directory on `PATH`.
    if let Some((_, inherited)) = setup.iter().find(|(name, _)| name == "PATH")
        && !inherited.is_empty()
    {
        path.push(b':');
        path.extend_from_slice(inherited.as_bytes());
    }
    set_variable(&mut setup, "PYTHONHOME", None);
    let venv = venv.as_os_str().to_os_string();
    set_variable(&mut setup, "VIRTUAL_ENV", Some(venv));
    set_variable(&mut setup, "PATH", Some(OsString::from_vec(path)));
    setup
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
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum TargetKind {
    /// An existing workspace whose configuration enables legacy commands.
    Authorized,
    /// The temporary `init` target. `config` is created later, only if absent.
    Bootstrap { config: PathBuf },
}

/// The workspace a legacy command acts on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LegacyTarget {
    pub(crate) root: PathBuf,
    /// The target's own `tools/winter-cli`, the legacy process's working directory.
    pub(crate) cli_dir: PathBuf,
    pub(crate) kind: TargetKind,
}

/// A validated target and implementation, before any setup effect.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LegacySelection {
    pub(crate) target: LegacyTarget,
    /// The caller's original working directory.
    pub(crate) invocation_cwd: PathBuf,
    /// The canonical `tools/winter-cli` that supplies the Python implementation.
    pub(crate) selected_cli: PathBuf,
}

/// Selects the target workspace and Python implementation for `request` run from `cwd`.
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
    use std::convert::Infallible;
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

    /// Preparation: the order of effects over real trees, with a fake or stubbed synchronizer.
    mod preparation {
        use std::fs::File;
        use std::os::fd::AsRawFd;
        use std::process::{Command, Stdio};
        use std::time::{Duration, Instant, SystemTime};

        use super::super::uv::stub;
        use super::super::venv::{Destination, Freshness, Shared};
        use super::*;

        /// What the fake does to the venv it was asked to synchronize.
        type Effect = fn(&SyncRun<'_>, &Path) -> Result<(), LegacyError>;

        struct FakeSync {
            /// Whether the synchronizer cannot be found.
            missing: bool,
            locates: usize,
            syncs: usize,
            effect: Effect,
        }

        impl FakeSync {
            fn new(effect: Effect) -> Self {
                Self {
                    missing: false,
                    locates: 0,
                    syncs: 0,
                    effect,
                }
            }
        }

        impl Synchronizer for FakeSync {
            fn locate(&mut self, _: &[(OsString, OsString)]) -> Result<PathBuf, LegacyError> {
                self.locates += 1;
                if self.missing {
                    return Err(LegacyError::Setup {
                        path: "uv".into(),
                        source: io::ErrorKind::NotFound.into(),
                    });
                }
                Ok("/fake/uv".into())
            }

            fn sync(&mut self, run: SyncRun<'_>) -> Result<(), LegacyError> {
                self.syncs += 1;
                let venv = run
                    .env
                    .iter()
                    .find(|(key, _)| key == "UV_PROJECT_ENVIRONMENT")
                    .map(|(_, value)| PathBuf::from(value))
                    .expect("the venv is named");
                (self.effect)(&run, &venv)
            }
        }

        fn install(_: &SyncRun<'_>, venv: &Path) -> Result<(), LegacyError> {
            let entrypoint = venv.join("bin/winter");
            write(&entrypoint, "#!/bin/sh\n");
            fs::set_permissions(&entrypoint, Permissions::from_mode(0o700)).unwrap();
            Ok(())
        }

        fn fail(_: &SyncRun<'_>, venv: &Path) -> Result<(), LegacyError> {
            install_partially(venv);
            Err(LegacyError::Sync {
                executable: "/fake/uv".into(),
                status: std::os::unix::process::ExitStatusExt::from_raw(3 << 8),
            })
        }

        fn install_partially(venv: &Path) {
            write(&venv.join("partial"), "");
        }

        fn env(cwd: &Path, inherited: &[(&str, &Path)]) -> LegacyEnv {
            LegacyEnv {
                cwd: cwd.to_path_buf(),
                inherited: inherited
                    .iter()
                    .map(|(key, value)| (OsString::from(key), value.as_os_str().to_os_string()))
                    .collect(),
                launch_time: "1700000000.5".into(),
            }
        }

        fn launch(
            request: LegacyRequest,
            cwd: &Path,
            synchronizer: &mut FakeSync,
        ) -> Result<ExecRequest, LegacyError> {
            let output = File::open("/dev/null").unwrap();
            prepare_launch(
                request,
                &env(cwd, &[]),
                &HostFiles,
                synchronizer,
                output.as_fd(),
            )
        }

        fn venv_of(root: &Path) -> PathBuf {
            root.join(CLI_DIR).join(".venv")
        }

        fn destination(root: &Path) -> Destination {
            Destination::resolve(&root.join(CLI_DIR), &[]).unwrap()
        }

        fn stamp(root: &Path) -> PathBuf {
            venv_of(root).join(".winter-sync-stamp")
        }

        fn freshness_of(root: &Path) -> Freshness {
            match destination(root).open().unwrap().shared().unwrap() {
                Shared::Warm(_) => Freshness::Warm,
                Shared::Stale(_) => Freshness::Stale,
            }
        }

        /// Leaves the venv of the workspace at `root` synchronized.
        fn warm(root: &Path) {
            let mut synchronizer = FakeSync::new(install);
            launch(ordinary(None), root, &mut synchronizer).unwrap();
            assert_eq!(synchronizer.syncs, 1);
        }

        #[test]
        fn a_refused_selection_changes_nothing_and_never_locates_the_synchronizer() {
            let _gate = super::super::test_gate::leasing();
            type Case = (fn(&Path), fn(&LegacyError) -> bool);
            let cases: [Case; 3] = [
                (
                    |ws| fs::remove_file(ws.join(CLI_DIR).join(ENTRY_MODULE)).unwrap(),
                    |error| matches!(error, LegacyError::InvalidSource { .. }),
                ),
                (
                    |ws| fs::remove_dir_all(ws.join(CLI_DIR)).unwrap(),
                    |error| matches!(error, LegacyError::MissingCli { .. }),
                ),
                (
                    |ws| fs::write(ws.join(CONFIG_FILE), "").unwrap(),
                    |error| matches!(error, LegacyError::Disabled { .. }),
                ),
            ];
            for (case, (break_tree, expected)) in cases.into_iter().enumerate() {
                let (_tree, root) = host_workspace();
                let ws = root.join("ws");
                break_tree(&ws);
                let before = snapshot(&root);
                let mut synchronizer = FakeSync::new(install);
                let error = launch(ordinary(None), &ws, &mut synchronizer).unwrap_err();
                assert!(expected(&error), "case {case}: {error:?}");
                assert_eq!(synchronizer.locates, 0, "case {case}");
                assert_eq!(snapshot(&root), before, "case {case}");
            }
        }

        #[test]
        fn an_init_index_that_names_no_init_argument_is_refused_before_any_effect() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let before = snapshot(&root);
            for index in [0, 1, usize::MAX] {
                let request = LegacyRequest {
                    init_index: Some(index),
                    ..ordinary(None)
                };
                let mut synchronizer = FakeSync::new(install);
                let result = launch(request, &root.join("ws"), &mut synchronizer);
                assert!(
                    matches!(&result, Err(LegacyError::Setup { source, .. })
                        if source.kind() == io::ErrorKind::InvalidInput),
                    "{index}: {result:?}"
                );
                assert_eq!(synchronizer.locates, 0);
            }
            assert_eq!(snapshot(&root), before);
        }

        #[test]
        fn a_stale_venv_is_synchronized_once_and_a_warm_one_never_locates() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            warm(&ws);
            assert_eq!(freshness_of(&ws), Freshness::Warm);
            let mut synchronizer = FakeSync::new(install);
            launch(ordinary(None), &ws, &mut synchronizer).unwrap();
            assert_eq!((synchronizer.locates, synchronizer.syncs), (0, 0));
        }

        #[test]
        fn the_stale_step_rereads_freshness_under_the_exclusive_lease() {
            let _gate = super::super::test_gate::leasing();
            for warmed_meanwhile in [true, false] {
                let (_tree, root) = host_workspace();
                let ws = root.join("ws");
                let selection = select(&ordinary(None), &ws, &HostFiles).unwrap();
                let Shared::Stale(lease) = destination(&ws).open().unwrap().shared().unwrap()
                else {
                    panic!("expected a stale venv");
                };
                let upgrading = lease.release().unwrap();
                if warmed_meanwhile {
                    warm(&ws);
                }
                let output = File::open("/dev/null").unwrap();
                let mut synchronizer = FakeSync::new(install);
                synchronize_stale(
                    upgrading,
                    &selection,
                    &venv_of(&ws),
                    &env(&ws, &[]),
                    &mut synchronizer,
                    output.as_fd(),
                )
                .unwrap()
                .shared()
                .unwrap();
                let expected = usize::from(!warmed_meanwhile);
                assert_eq!(
                    (synchronizer.locates, synchronizer.syncs),
                    (expected, expected)
                );
            }
        }

        #[track_caller]
        fn assert_busy_without_synchronizing(ws: &Path) {
            let mut synchronizer = FakeSync::new(install);
            let result = launch(ordinary(None), ws, &mut synchronizer);
            assert!(
                matches!(&result, Err(LegacyError::Busy { venv }) if *venv == venv_of(ws)),
                "{result:?}"
            );
            assert_eq!((synchronizer.locates, synchronizer.syncs), (0, 0));
        }

        #[test]
        fn contention_is_busy_without_touching_the_synchronizer() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            let Shared::Stale(reader) = destination(&ws).open().unwrap().shared().unwrap() else {
                panic!("expected a stale venv");
            };
            // Another reader blocks the upgrade.
            assert_busy_without_synchronizing(&ws);
            let (writer, _) = reader.release().unwrap().exclusive().unwrap();
            // A writer blocks the shared lease.
            assert_busy_without_synchronizing(&ws);
            drop(writer);
        }

        /// A tree whose venv is stale but has a stamp to lose.
        fn outdated() -> (tempfile::TempDir, PathBuf) {
            let (tree, root) = host_workspace();
            let ws = root.join("ws");
            warm(&ws);
            fs::remove_file(venv_of(&ws).join("bin/winter")).unwrap();
            assert!(stamp(&ws).is_file());
            (tree, ws)
        }

        #[test]
        fn a_failed_synchronization_leaves_no_stamp_and_releases_the_lease() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, ws) = outdated();
            let result = launch(ordinary(None), &ws, &mut FakeSync::new(fail));
            assert!(
                matches!(result, Err(LegacyError::Sync { .. })),
                "{result:?}"
            );
            assert!(!stamp(&ws).exists());
            warm(&ws);
        }

        #[test]
        fn a_missing_synchronizer_leaves_the_stamp_as_it_was() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, ws) = outdated();
            let before = fs::read(stamp(&ws)).unwrap();
            let mut synchronizer = FakeSync::new(install);
            synchronizer.missing = true;
            let result = launch(ordinary(None), &ws, &mut synchronizer);
            assert!(
                matches!(&result, Err(LegacyError::Setup { path, .. }) if path == Path::new("uv")),
                "{result:?}"
            );
            assert_eq!(synchronizer.syncs, 0);
            assert_eq!(fs::read(stamp(&ws)).unwrap(), before);
        }

        #[test]
        fn an_entry_point_that_was_never_installed_is_handed_over_to_fail_as_missing() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            for _ in 0..2 {
                // The synchronization succeeds but installs no entry point.
                let mut synchronizer = FakeSync::new(|_, venv| {
                    install_partially(venv);
                    Ok(())
                });
                let exec = launch(ordinary(None), &ws, &mut synchronizer).unwrap();
                assert_eq!(exec.executable, venv_of(&ws).join("bin/winter"));
                assert!(!exec.executable.exists());
                // Still stale, so a repaired project is synchronized again.
                assert_eq!(synchronizer.syncs, 1);
            }
        }

        #[test]
        fn bootstrap_writes_nothing_unless_the_venv_is_ready() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            fs::remove_dir_all(ws.join(".winter")).unwrap();
            let result = launch(init(None), &ws, &mut FakeSync::new(fail));
            assert!(
                matches!(result, Err(LegacyError::Sync { .. })),
                "{result:?}"
            );
            assert!(!ws.join(".winter").exists());

            let Shared::Stale(reader) = destination(&ws).open().unwrap().shared().unwrap() else {
                panic!("expected a stale venv");
            };
            let (writer, _) = reader.release().unwrap().exclusive().unwrap();
            let result = launch(init(None), &ws, &mut FakeSync::new(install));
            assert!(
                matches!(result, Err(LegacyError::Busy { .. })),
                "{result:?}"
            );
            assert!(!ws.join(".winter").exists());
            drop(writer);
        }

        #[test]
        fn a_failed_invalidation_never_runs_the_synchronizer() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, ws) = outdated();
            let venv = venv_of(&ws);
            let before = fs::read(stamp(&ws)).unwrap();
            fs::set_permissions(&venv, Permissions::from_mode(0o500)).unwrap();
            // A privileged user bypasses permissions, so there is nothing to observe.
            let denied = File::create(venv.join("probe")).is_err();
            let mut synchronizer = FakeSync::new(install);
            let result = launch(ordinary(None), &ws, &mut synchronizer);
            fs::set_permissions(&venv, Permissions::from_mode(0o700)).unwrap();
            if denied {
                assert!(
                    matches!(&result, Err(LegacyError::Setup { path, .. }) if *path == stamp(&ws)),
                    "{result:?}"
                );
                assert_eq!(synchronizer.syncs, 0);
                assert_eq!(fs::read(stamp(&ws)).unwrap(), before);
            }
        }

        #[test]
        fn a_failed_publication_produces_no_request_and_no_stamp() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, ws) = outdated();
            // A directory where the stamp goes cannot be renamed over.
            let mut synchronizer = FakeSync::new(|run, venv| {
                write(&venv.join(".winter-sync-stamp/child"), "");
                install(run, venv)
            });
            let result = launch(ordinary(None), &ws, &mut synchronizer);
            assert!(
                matches!(&result, Err(LegacyError::Setup { path, .. }) if *path == stamp(&ws)),
                "{result:?}"
            );
            assert!(!stamp(&ws).is_file());
        }

        #[test]
        fn a_venv_that_is_not_warm_at_reacquisition_is_busy() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            // An input newer than the stamp about to be published.
            let mut synchronizer = FakeSync::new(|run, venv| {
                let input = run.selected_cli.join("uv.lock");
                let file = File::create(input).unwrap();
                file.set_modified(SystemTime::now() + Duration::from_secs(3600))
                    .unwrap();
                install(run, venv)
            });
            let result = launch(ordinary(None), &ws, &mut synchronizer);
            assert!(
                matches!(result, Err(LegacyError::Busy { .. })),
                "{result:?}"
            );
            assert_eq!(synchronizer.syncs, 1);
        }

        #[test]
        fn the_request_hands_over_to_the_venv_with_the_shared_lease_held() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            let implementation = root.join("impl");
            write_source(&implementation);
            let mut synchronizer = FakeSync::new(|run, venv| {
                assert!(run.selected_cli.ends_with("impl/tools/winter-cli"));
                assert!(run.cwd.ends_with("ws/tools/winter-cli"));
                install(run, venv)
            });
            let request = ordinary(Some(&implementation));
            let exec = launch(request, &ws, &mut synchronizer).unwrap();
            let venv = venv_of(&implementation);
            assert_eq!(exec.executable, venv.join("bin/winter"));
            assert_eq!(exec.args, ["ws"]);
            assert_eq!(exec.cwd, Some(ws.join(CLI_DIR)));
            assert_eq!(exec.inherited_fds.len(), 1);

            let probe = File::open(destination(&implementation).lease_file).unwrap();
            let lock = |mode| {
                // SAFETY: flock takes no pointers, and `probe` is open.
                unsafe { libc::flock(probe.as_raw_fd(), mode | libc::LOCK_NB) }
            };
            // Shared, not exclusive: other commands can run beside this one.
            assert_eq!(lock(libc::LOCK_SH), 0);
            assert_eq!(lock(libc::LOCK_UN), 0);
            assert_eq!(lock(libc::LOCK_EX), -1);
            drop(exec);
            assert_eq!(lock(libc::LOCK_EX), 0);
        }

        #[test]
        fn bootstrap_creates_an_empty_config_only_when_absent() {
            let _gate = super::super::test_gate::leasing();
            for existing in [None, Some("kept = 1\n")] {
                let (_tree, root) = host_workspace();
                let ws = root.join("ws");
                fs::remove_dir_all(ws.join(".winter")).unwrap();
                if let Some(content) = existing {
                    write(&ws.join(CONFIG_FILE), content);
                }
                let exec = launch(init(None), &ws, &mut FakeSync::new(install)).unwrap();
                assert_eq!(exec.args, ["ws", "init"]);
                assert_eq!(
                    fs::read_to_string(ws.join(CONFIG_FILE)).unwrap(),
                    existing.unwrap_or("")
                );
                drop(exec);
                // Bootstrap never opts the workspace in.
                let result = launch(ordinary(None), &ws, &mut FakeSync::new(install));
                assert!(
                    matches!(result, Err(LegacyError::Disabled { .. })),
                    "{result:?}"
                );
            }
        }

        #[test]
        fn a_failed_bootstrap_launch_deletes_nothing() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            write(&ws.join(CONFIG_FILE), "kept = 1\n");
            let before = snapshot(&ws.join(".winter"));
            launch(init(None), &ws, &mut FakeSync::new(fail)).unwrap_err();
            assert_eq!(snapshot(&ws.join(".winter")), before);

            struct Refusing;
            impl Process for Refusing {
                fn replace(&mut self, _: ExecRequest) -> io::Result<Infallible> {
                    Err(io::ErrorKind::PermissionDenied.into())
                }
            }
            struct Fake;
            impl LegacySetup for Fake {
                fn prepare(
                    &mut self,
                    request: LegacyRequest,
                    env: &LegacyEnv,
                ) -> Result<ExecRequest, LegacyError> {
                    launch(request, &env.cwd, &mut FakeSync::new(install))
                }
            }
            fs::remove_dir_all(ws.join(".winter")).unwrap();
            let error = run_legacy(init(None), &env(&ws, &[]), &mut Fake, &mut Refusing);
            assert!(
                matches!(&error, Err(LegacyError::Replacement { executable, .. })
                    if *executable == venv_of(&ws).join("bin/winter")),
                "{error:?}"
            );
            assert_eq!(fs::read(ws.join(CONFIG_FILE)).unwrap(), b"");
            assert!(venv_of(&ws).join("bin/winter").is_file());
        }

        #[test]
        fn a_bootstrap_write_failure_is_a_setup_error() {
            let _gate = super::super::test_gate::leasing();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            fs::remove_dir_all(ws.join(".winter")).unwrap();
            write(&ws.join(".winter"), "a file");
            let result = launch(init(None), &ws, &mut FakeSync::new(install));
            assert!(
                matches!(&result, Err(LegacyError::Setup { path, .. })
                    if *path == ws.join(".winter")),
                "{result:?}"
            );
            assert_eq!(fs::read(ws.join(".winter")).unwrap(), b"a file");
        }

        const INSTALL_STUB: &str = r#"mkdir -p "$UV_PROJECT_ENVIRONMENT/bin"
printf '#!/bin/sh\n' > "$UV_PROJECT_ENVIRONMENT/bin/winter"
chmod 700 "$UV_PROJECT_ENVIRONMENT/bin/winter""#;

        #[test]
        fn a_stub_uv_writes_only_its_source_lockfile_and_cache() {
            let _gate = super::super::test_gate::spawning();
            let (_tree, root) = host_workspace();
            let ws = root.join("ws");
            let implementation = root.join("impl");
            write_source(&implementation);
            let marker = root.join("decoy-ran");
            let decoys = root.join("decoys");
            write(&decoys.join("cache/winter/versions/pinned"), "rust cache");
            write(&decoys.join("config/winter/config.toml"), "default");
            write(&ws.join(".winterrc"), "pin");
            let installed = decoys.join("bin/winter");
            write(
                &installed,
                format!("#!/bin/sh\n: > '{}'\n", marker.display()),
            );
            fs::set_permissions(&installed, Permissions::from_mode(0o755)).unwrap();
            let bin = root.join("bin");
            stub::write(
                &bin,
                &format!(
                    r#"echo locked > "$3/uv.lock"
mkdir -p "$UV_CACHE_DIR" && echo cached > "$UV_CACHE_DIR/entry"
{INSTALL_STUB}"#
                ),
            );
            let path = std::env::join_paths([
                bin.clone(),
                installed.parent().unwrap().to_path_buf(),
                "/usr/bin".into(),
                "/bin".into(),
            ])
            .unwrap();
            let cache = root.join("uv-cache");
            let env = env(
                &ws,
                &[
                    ("PATH", Path::new(&path)),
                    ("UV_CACHE_DIR", &cache),
                    ("XDG_CACHE_HOME", &decoys.join("cache")),
                    ("XDG_CONFIG_HOME", &decoys.join("config")),
                ],
            );
            let before = (snapshot(&decoys), fs::read(ws.join(".winterrc")).unwrap());
            HostLegacySetup
                .prepare(ordinary(Some(&implementation)), &env)
                .unwrap();
            let lock = implementation.join(CLI_DIR).join("uv.lock");
            assert_eq!(fs::read(lock).unwrap(), b"locked\n");
            assert_eq!(fs::read(cache.join("entry")).unwrap(), b"cached\n");
            assert_eq!(
                (snapshot(&decoys), fs::read(ws.join(".winterrc")).unwrap()),
                before
            );
            assert!(!marker.exists());
        }

        const CHILD_ROOT: &str = "WINTER_TEST_HOST_SETUP_ROOT";
        const CHILD_PASSED: i32 = 42;

        /// Runs only as the child of the test below, which captures its streams.
        #[test]
        fn host_setup_child() {
            let Some(root) = std::env::var_os(CHILD_ROOT) else {
                return;
            };
            let root = PathBuf::from(root);
            let ws = root.join("ws");
            let path = std::env::join_paths([root.join("bin"), "/usr/bin".into(), "/bin".into()]);
            let env = env(&ws, &[("PATH", Path::new(&path.unwrap()))]);
            HostLegacySetup.prepare(ordinary(None), &env).unwrap();
            std::process::exit(CHILD_PASSED);
        }

        #[test]
        fn host_setup_sends_both_synchronizer_streams_to_standard_error() {
            let _gate = super::super::test_gate::spawning();
            let (_tree, root) = host_workspace();
            stub::write(
                &root.join("bin"),
                &format!("echo from-stub-stdout\necho from-stub-stderr >&2\n{INSTALL_STUB}"),
            );
            let stdout = File::create(root.join("stdout")).unwrap();
            let stderr = File::create(root.join("stderr")).unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args(["--exact", &format!("{module}::host_setup_child")])
                .arg("--test-threads=1")
                .env_clear()
                .env(CHILD_ROOT, &root)
                .stdin(Stdio::null())
                .stdout(stdout)
                .stderr(stderr);
            let mut child = command.spawn().unwrap();
            let deadline = Instant::now() + Duration::from_secs(30);
            let status = loop {
                if let Some(status) = child.try_wait().unwrap() {
                    break status;
                }
                if Instant::now() >= deadline {
                    child.kill().unwrap();
                    child.wait().unwrap();
                    panic!("the child did not exit");
                }
                std::thread::sleep(Duration::from_millis(10));
            };
            let read = |name| fs::read_to_string(root.join(name)).unwrap();
            let (stdout, stderr) = (read("stdout"), read("stderr"));
            assert_eq!(status.code(), Some(CHILD_PASSED), "{stdout}{stderr}");
            for line in ["from-stub-stdout", "from-stub-stderr"] {
                assert!(stderr.contains(line), "{stderr}");
            }
            assert!(!stdout.contains("from-stub"), "{stdout}");
        }
    }

    fn entries(pairs: &[(&[u8], &[u8])]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(key, value)| {
                (
                    OsString::from_vec(key.to_vec()),
                    OsString::from_vec(value.to_vec()),
                )
            })
            .collect()
    }

    fn sorted(mut env: Vec<(OsString, OsString)>) -> Vec<(OsString, OsString)> {
        env.sort();
        env
    }

    #[test]
    fn handoff_environments_by_value() {
        let inherited = entries(&[
            (b"KEEP\xfd", b"\xff"),
            (b"WINTER_INVOKED_AS", b"a"),
            (b"WINTER_INVOKED_AS", b"b"),
            (b"WINTER_INVOCATION_CWD", b"/stale"),
            (b"WINTER_LAUNCH_TIME", b"1"),
            (b"WINTER_LAUNCH_TIME", b"2"),
            (b"PYTHONHOME", b"/python"),
            (b"UV_CACHE_DIR", b"/cache"),
            (b"UV_PROJECT_ENVIRONMENT", b"relative"),
            (b"VIRTUAL_ENV", b"/other"),
            (b"PATH", b"/a:/b"),
        ]);
        let setup = setup_env(&inherited, Path::new("/from"), OsStr::new("99.5"));
        let kept: [(&[u8], &[u8]); 6] = [
            (b"KEEP\xfd", b"\xff"),
            (b"UV_CACHE_DIR", b"/cache"),
            (b"WINTER_INVOCATION_CWD", b"/from"),
            (b"WINTER_LAUNCH_TIME", b"99.5"),
            (b"PYTHONHOME", b"/python"),
            (b"PATH", b"/a:/b"),
        ];
        let mut expected = entries(&kept);
        expected.extend(entries(&[
            (b"UV_PROJECT_ENVIRONMENT", b"relative"),
            (b"VIRTUAL_ENV", b"/other"),
        ]));
        assert_eq!(sorted(setup.clone()), sorted(expected));

        let venv = Path::new("/venv");
        let mut expected = entries(&kept);
        expected.extend(entries(&[
            (b"UV_PROJECT_ENVIRONMENT", b"/venv"),
            (b"VIRTUAL_ENV", b"/other"),
        ]));
        assert_eq!(sorted(sync_env(setup.clone(), venv)), sorted(expected));

        let expected = entries(&[
            (b"KEEP\xfd", b"\xff"),
            (b"UV_CACHE_DIR", b"/cache"),
            (b"UV_PROJECT_ENVIRONMENT", b"relative"),
            (b"WINTER_INVOCATION_CWD", b"/from"),
            (b"WINTER_LAUNCH_TIME", b"99.5"),
            (b"VIRTUAL_ENV", b"/venv"),
            (b"PATH", b"/venv/bin:/a:/b"),
        ]);
        assert_eq!(sorted(exec_env(setup, venv)), sorted(expected));

        for absent in [entries(&[]), entries(&[(b"PATH", b"")])] {
            let expected = entries(&[(b"VIRTUAL_ENV", b"/venv"), (b"PATH", b"/venv/bin")]);
            assert_eq!(sorted(exec_env(absent, venv)), sorted(expected));
        }
    }

    #[test]
    fn only_the_init_token_is_rewritten() {
        let args = |words: &[&str]| words.iter().map(OsString::from).collect::<Vec<_>>();
        let ordinary = args(&["--verbose", "ws", "init"]);
        assert_eq!(legacy_args(ordinary.clone(), None), ordinary);
        assert_eq!(
            legacy_args(args(&["init", "--json"]), Some(0)),
            args(&["ws", "init", "--json"])
        );
        // A source override is already gone from the arguments, so the index is all there is.
        assert_eq!(
            legacy_args(args(&["-v", "init", "init"]), Some(1)),
            args(&["-v", "ws", "init", "init"])
        );
    }
}
