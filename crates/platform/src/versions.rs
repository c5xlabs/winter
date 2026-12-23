//! Version discovery, ordering, guarded acquisition and narrow local coordination ports.

use std::cmp::Ordering;
use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};

use crate::dispatch::entry_dir;
use crate::{
    ConfigFiles, DispatchEnv, DispatchError, DispatchRequest, ExecRequest, InstallError,
    InstallFailure, InstallOutcome, InstallReport, InstallScope, OfflineSource, Release,
    ReleaseSource, Role, RoleResult, RoleView, Selection, SelectionSource, SourceError, Version,
    VersionCache, ViewFiles, prepare, resolve, run_install,
};

mod defaults;

pub use defaults::HostUserDefaults;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    Exact(Version),
    Latest,
}

pub enum Access<'a> {
    Offline,
    Online {
        catalog: &'a dyn ReleaseCatalog,
        source: &'a dyn ReleaseSource,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub version: Version,
    pub prerelease: bool,
}

pub trait ReleaseCatalog {
    fn releases(&self, role: Role, target: &'static str) -> Result<Vec<Published>, CatalogError>;
}

#[derive(Debug, thiserror::Error)]
#[error("catalog {repository}, page {page}: {cause}")]
pub struct CatalogError {
    pub repository: &'static str,
    pub page: u32,
    #[source]
    pub cause: CatalogFault,
}

#[derive(Debug, thiserror::Error)]
pub enum CatalogFault {
    #[error("release source: {0}")]
    Source(#[source] SourceError),
    #[error("repository unavailable")]
    RepositoryUnavailable,
    #[error("invalid catalog page")]
    InvalidPage,
    #[error("catalog limit exceeded")]
    Limit,
    #[error("conflicting classification for {}", .0.as_str())]
    ConflictingTag(Version),
}

#[derive(Debug, thiserror::Error)]
pub enum DiscoveryError {
    #[error("release discovery requires online access")]
    OfflineCatalog,
    #[error("no stable release found")]
    NoStable,
    #[error("release discovery failed: {0}")]
    Catalog(#[source] CatalogError),
}

/// Compare exact versions without converting arbitrarily wide numeric identifiers to integers.
pub fn compare_versions(left: &Version, right: &Version) -> Ordering {
    fn numeric(a: &str, b: &str) -> Ordering {
        let a = a.trim_start_matches('0');
        let b = b.trim_start_matches('0');
        a.len().cmp(&b.len()).then_with(|| a.cmp(b))
    }
    let (lc, lp) = left
        .as_str()
        .split_once('-')
        .map_or((left.as_str(), None), |(c, p)| (c, Some(p)));
    let (rc, rp) = right
        .as_str()
        .split_once('-')
        .map_or((right.as_str(), None), |(c, p)| (c, Some(p)));
    let core = lc
        .split('.')
        .zip(rc.split('.'))
        .map(|(a, b)| numeric(a, b))
        .find(|o| *o != Ordering::Equal)
        .unwrap_or(Ordering::Equal);
    core.then_with(|| match (lp, rp) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let mut a = a.split('.');
            let mut b = b.split('.');
            loop {
                match (a.next(), b.next()) {
                    (None, None) => break Ordering::Equal,
                    (None, Some(_)) => break Ordering::Less,
                    (Some(_), None) => break Ordering::Greater,
                    (Some(a), Some(b)) => {
                        let an = a.bytes().all(|x| x.is_ascii_digit());
                        let bn = b.bytes().all(|x| x.is_ascii_digit());
                        let order = match (an, bn) {
                            (true, true) => numeric(a, b),
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            (false, false) => a.cmp(b),
                        };
                        if order != Ordering::Equal {
                            break order;
                        }
                    }
                }
            }
        }
    })
    .then_with(|| left.as_str().cmp(right.as_str()))
}

/// Sort inventory in descending version order, independent of input order.
pub fn sort_published(releases: &mut [Published]) {
    releases.sort_by(|a, b| {
        compare_versions(&b.version, &a.version).then_with(|| a.prerelease.cmp(&b.prerelease))
    });
}

/// Find the latest stable release, preserving discovery failures.
pub fn latest_stable(
    catalog: Option<&dyn ReleaseCatalog>,
    role: Role,
    target: &'static str,
) -> Result<Version, DiscoveryError> {
    catalog
        .ok_or(DiscoveryError::OfflineCatalog)?
        .releases(role, target)
        .map_err(DiscoveryError::Catalog)?
        .into_iter()
        .filter(|p| !p.prerelease && !p.version.as_str().contains('-'))
        .map(|p| p.version)
        .max_by(compare_versions)
        .ok_or(DiscoveryError::NoStable)
}

/// The exact version `wanted` asks of `role` on `target`.
///
/// An exact request passes through without reading `catalog`. The latest one reads it once and
/// names the highest stable release, whether or not that release can then be acquired. A `None`
/// catalog is offline access.
pub fn resolve_wanted(
    wanted: Wanted,
    role: Role,
    target: &'static str,
    catalog: Option<&dyn ReleaseCatalog>,
) -> Result<Version, DiscoveryError> {
    match wanted {
        Wanted::Exact(version) => Ok(version),
        Wanted::Latest => latest_stable(catalog, role, target),
    }
}

/// Which version of a role [`install_resolved`] is to resolve.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    /// The effective selection, or the latest stable release when the role has none.
    Effective,
    /// The latest stable release, whatever is selected.
    Latest,
}

/// Installs a version of `role` that the command line leaves to be resolved: a role alone asks
/// for [`Resolution::Effective`], and `latest` for [`Resolution::Latest`].
///
/// The selection is observed once through `files`, and an invalid one fails the role rather than
/// counting as none. The catalog is read only to find the latest release, which is never
/// replaced by a lower one. The resolved release is installed into `env.cache_home` as a named
/// one is. A successful [`Resolution::Latest`] reports the selection that names another version,
/// and no selection is written.
pub fn install_resolved(
    role: Role,
    resolution: Resolution,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    cache: &dyn VersionCache,
    access: Access<'_>,
) -> InstallReport {
    let unresolved = |failure| InstallReport {
        results: vec![RoleResult {
            role,
            version: None,
            result: Err(failure),
        }],
        unselected: None,
        still_selected: None,
    };
    let view = ViewFiles::new(files);
    let selected = match view.effective(role, env) {
        Ok(selected) => selected,
        Err(error) => return unresolved(InstallFailure::Config(error)),
    };
    let (catalog, source): (Option<&dyn ReleaseCatalog>, &dyn ReleaseSource) = match access {
        Access::Offline => (None, &OfflineSource),
        Access::Online { catalog, source } => (Some(catalog), source),
    };
    let wanted = match &selected {
        Some(selection) if resolution == Resolution::Effective => {
            Wanted::Exact(selection.version.clone())
        }
        _ => Wanted::Latest,
    };
    let version = match resolve_wanted(wanted, role, env.target, catalog) {
        Ok(version) => version,
        Err(error) => {
            return unresolved(InstallFailure::Discovery {
                role,
                target: env.target,
                error,
            });
        }
    };
    let mut report = run_install(
        InstallScope::Release(role, version.clone()),
        env.target,
        &env.cache_home,
        &view,
        cache,
        source,
    );
    let installed = report.results.iter().all(|entry| entry.result.is_ok());
    report.still_selected = selected.filter(|selection| {
        resolution == Resolution::Latest && installed && selection.version != version
    });
    report
}

/// A fetched release whose published entry may not be durable yet.
#[derive(Debug)]
pub struct FetchWarning {
    pub release: Release,
    pub error: io::Error,
}

/// What [`ensure_ready`] came to.
pub struct Readiness {
    /// The guard over the validated entry, or why there is none.
    pub entry: Result<Box<dyn HeldEntry>, ReadyError>,
    /// The warning of a fetch this call committed, whether or not the entry was then held.
    pub warning: Option<FetchWarning>,
}

/// Why [`ensure_ready`] holds no entry.
#[derive(Debug, thiserror::Error)]
pub enum ReadyError {
    /// The release is absent and there is no source to fetch it from.
    #[error("{} {} is not cached", .release.role.name(), .release.version.as_str())]
    Missing { release: Release },
    /// The entry seen or fetched was not there, or was another, by the time it was held.
    #[error(
        "cache entry for {} {} changed; retry",
        .release.role.name(),
        .release.version.as_str()
    )]
    Changed { release: Release },
    /// The entry is there and cannot be used.
    #[error("{cause}")]
    Cache {
        release: Release,
        #[source]
        cause: CacheError,
    },
    #[error(transparent)]
    Install(InstallError),
}

/// Holds a validated cache entry of exactly `release`, fetching it first only when it is absent.
///
/// The entry is inspected through `view` before anything else: one that is invalid or unreadable
/// is refused without reaching `cache` or `source`. An absent one is installed through `cache`
/// from `source`, and a `None` source is offline access. No other release is ever tried.
pub fn ensure_ready(
    release: &Release,
    cache_home: &Path,
    view: &dyn CacheView,
    cache: &dyn VersionCache,
    source: Option<&dyn ReleaseSource>,
) -> Readiness {
    let mut warning = None;
    let entry = acquire(release, cache_home, view, cache, source, &mut warning);
    Readiness { entry, warning }
}

fn acquire(
    release: &Release,
    cache_home: &Path,
    view: &dyn CacheView,
    cache: &dyn VersionCache,
    source: Option<&dyn ReleaseSource>,
    warning: &mut Option<FetchWarning>,
) -> Result<Box<dyn HeldEntry>, ReadyError> {
    let refused = |cause| ReadyError::Cache {
        release: release.clone(),
        cause,
    };
    let changed = || ReadyError::Changed {
        release: release.clone(),
    };
    match view.inspect(cache_home, release).map_err(refused)? {
        Entry::Ready(_) => {}
        Entry::Invalid(fault) => return Err(refused(CacheError::Invalid(fault))),
        Entry::Absent => {
            let source = source.ok_or_else(|| ReadyError::Missing {
                release: release.clone(),
            })?;
            let outcome = cache
                .install(release, cache_home, source)
                .map_err(ReadyError::Install)?;
            if let InstallOutcome::Fetched {
                sync_warning: Some(error),
            } = outcome
            {
                *warning = Some(FetchWarning {
                    release: release.clone(),
                    error,
                });
            }
        }
    }
    let held = view
        .hold(cache_home, release)
        .map_err(|cause| match cause {
            CacheError::Missing | CacheError::Changed => changed(),
            cause => refused(cause),
        })?;
    if held.release() != release {
        return Err(changed());
    }
    Ok(held)
}

/// A handoff to a cached component whose entry is checked and held.
///
/// The entry stays held for as long as `entry` lives, so keep it until the replacement has been
/// attempted.
pub struct Prepared {
    pub request: ExecRequest,
    pub selection: Selection,
    pub entry: Box<dyn HeldEntry>,
}

/// Resolves the version of `req.role` and builds its handoff from a held entry of the cache.
///
/// The entry is held through `view`, which fetches, installs and writes nothing. `files`
/// supplies the selection alone: the manifest is the one `view` read under the guard.
/// `env.cache_home` must be absolute.
pub fn prepare_dispatch(
    req: DispatchRequest,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    view: &dyn CacheView,
) -> Result<Prepared, DispatchError> {
    let selection = resolve(req.role, env, files)?;
    let release = Release {
        role: selection.role,
        version: selection.version.clone(),
        target: env.target,
    };
    let entry = view
        .hold(&env.cache_home, &release)
        .map_err(|cause| unheld(cause, &selection, env))?;
    handoff(selection, &release, entry, req, env)
}

/// Builds the handoff of `selection` from `entry`, which has to be the held entry of `release`
/// and is kept in the result. The executable the manifest names has to be the one checked under
/// the guard.
fn handoff(
    selection: Selection,
    release: &Release,
    entry: Box<dyn HeldEntry>,
    req: DispatchRequest,
    env: &DispatchEnv,
) -> Result<Prepared, DispatchError> {
    let refused = |cause| DispatchError::Cache {
        selection: selection.clone(),
        cause,
    };
    if entry.release() != release {
        return Err(refused(CacheError::Changed));
    }
    let request = prepare(&selection, req, env, entry.manifest())?;
    let executable = std::path::absolute(&request.executable)
        .map_err(|error| refused(CacheError::Io(request.executable.clone(), error)))?;
    if executable != entry.executable() {
        return Err(refused(CacheError::Changed));
    }
    Ok(Prepared {
        request,
        selection,
        entry,
    })
}

/// A one-off launch of an exact release, whatever is selected.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunRequest {
    pub role: Role,
    pub version: Version,
    /// Every token after the delimiter, unchanged.
    pub args: Vec<OsString>,
}

/// What [`prepare_run`] came to.
pub struct Launch {
    /// The handoff, held, or why there is none.
    pub prepared: Result<Prepared, DispatchError>,
    /// The warning of a fetch this launch committed, whether or not it was then prepared.
    pub warning: Option<FetchWarning>,
}

/// Builds the handoff to exactly `request.version` of `request.role`, fetching it first only
/// when it is absent from `env.cache_home`.
///
/// No selection, catalog or user default is read or written: the version's source is
/// [`SelectionSource::Argument`]. The entry is acquired through [`ensure_ready`] with `source`,
/// `None` being offline access, and no other release is ever tried. The handoff is built under
/// the guard exactly as for [`prepare_dispatch`]. `env.cache_home` must be absolute.
pub fn prepare_run(
    request: RunRequest,
    env: &DispatchEnv,
    view: &dyn CacheView,
    cache: &dyn VersionCache,
    source: Option<&dyn ReleaseSource>,
) -> Launch {
    let RunRequest {
        role,
        version,
        args,
    } = request;
    let release = Release {
        role,
        version: version.clone(),
        target: env.target,
    };
    let selection = Selection {
        role,
        version,
        source: SelectionSource::Argument,
    };
    let Readiness { entry, warning } = ensure_ready(&release, &env.cache_home, view, cache, source);
    let prepared = match entry {
        Ok(entry) => handoff(
            selection,
            &release,
            entry,
            DispatchRequest { role, args },
            env,
        ),
        Err(error) => Err(unready(error, selection, env)),
    };
    Launch { prepared, warning }
}

/// The dispatch failure of a release [`ensure_ready`] could not hold.
fn unready(error: ReadyError, selection: Selection, env: &DispatchEnv) -> DispatchError {
    match error {
        ReadyError::Missing { .. } => unheld(CacheError::Missing, &selection, env),
        ReadyError::Changed { .. } => DispatchError::Cache {
            selection,
            cause: CacheError::Changed,
        },
        ReadyError::Cache { cause, .. } => unheld(cause, &selection, env),
        ReadyError::Install(source) => DispatchError::Install {
            selection,
            source: Box::new(source),
        },
    }
}

/// A user default an ordinary invocation saved because the role had no selection.
#[derive(Debug)]
pub struct SavedDefault {
    pub role: Role,
    pub version: Version,
    pub publication: Publication,
}

/// Why [`prepare_launch`] built no handoff.
#[derive(Debug, thiserror::Error)]
pub enum LaunchFailure {
    #[error(transparent)]
    Dispatch(#[from] DispatchError),
    /// The role had no selection and its latest stable release could not be named.
    #[error("{error}")]
    Discovery {
        role: Role,
        #[source]
        error: DiscoveryError,
    },
    /// The verified first release could not be saved as the user default.
    #[error("{error}")]
    Save {
        role: Role,
        version: Version,
        #[source]
        error: Box<DefaultError>,
    },
}

/// What [`prepare_launch`] came to.
pub struct Dispatched {
    /// The handoff, held, or why there is none.
    pub prepared: Result<Prepared, LaunchFailure>,
    /// The warning of every fetch committed on the way, in order, however the launch ended.
    pub warnings: Vec<FetchWarning>,
    /// The default saved on the way, which stands whatever the launch then comes to.
    pub saved: Option<SavedDefault>,
}

/// Builds the handoff of an ordinary invocation of `req.role`, acquiring and remembering its
/// release as needed.
///
/// A selection is read once, and only its exact release is held through [`ensure_ready`],
/// fetched first when absent and online; no catalog is read. A configuration that cannot be
/// read is a failure, never an absent selection. With no selection at all, online access names
/// the latest stable release and commits it as the user default through [`commit_default`]
/// before the handoff is built; when a competing invocation selected the role first, its
/// selection is launched instead and nothing is saved. Offline, no selection is a
/// [`DispatchError::NoSelection`]: no cached release is ever guessed. `env.cache_home` must be
/// absolute.
#[allow(clippy::too_many_arguments)]
pub fn prepare_launch(
    req: DispatchRequest,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    defaults: &dyn UserDefaults,
    view: &dyn CacheView,
    cache: &dyn VersionCache,
    access: Access<'_>,
) -> Dispatched {
    let mut warnings = Vec::new();
    let mut saved = None;
    let ports = LaunchPorts {
        env,
        files,
        defaults,
        view,
        cache,
    };
    let prepared = launch(req, &ports, access, &mut warnings, &mut saved);
    Dispatched {
        prepared,
        warnings,
        saved,
    }
}

struct LaunchPorts<'a> {
    env: &'a DispatchEnv,
    files: &'a dyn ConfigFiles,
    defaults: &'a dyn UserDefaults,
    view: &'a dyn CacheView,
    cache: &'a dyn VersionCache,
}

fn launch(
    req: DispatchRequest,
    ports: &LaunchPorts<'_>,
    access: Access<'_>,
    warnings: &mut Vec<FetchWarning>,
    saved: &mut Option<SavedDefault>,
) -> Result<Prepared, LaunchFailure> {
    let LaunchPorts {
        env,
        files,
        defaults: _,
        view,
        cache,
    } = *ports;
    let role = req.role;
    let (catalog, source) = match access {
        Access::Offline => (None, None),
        Access::Online { catalog, source } => (Some(catalog), Some(source)),
    };
    let release = |version: &Version| Release {
        role,
        version: version.clone(),
        target: env.target,
    };
    let selection = match resolve(role, env, files) {
        Ok(selection) => selection,
        Err(error @ DispatchError::NoSelection { .. }) if catalog.is_none() => {
            return Err(error.into());
        }
        Err(DispatchError::NoSelection { .. }) => {
            let version = latest_stable(catalog, role, env.target)
                .map_err(|error| LaunchFailure::Discovery { role, error })?;
            return first(req, ports, version, source, warnings, saved);
        }
        Err(error) => return Err(error.into()),
    };
    let wanted = release(&selection.version);
    let Readiness { entry, warning } = ensure_ready(&wanted, &env.cache_home, view, cache, source);
    warnings.extend(warning);
    let entry = entry.map_err(|error| unready(error, selection.clone(), env))?;
    Ok(handoff(selection, &wanted, entry, req, env)?)
}

/// Saves `version` as the default of a role that had no selection, then builds the handoff of
/// whichever selection the configuration holds once the save is judged.
fn first(
    req: DispatchRequest,
    ports: &LaunchPorts<'_>,
    version: Version,
    source: Option<&dyn ReleaseSource>,
    warnings: &mut Vec<FetchWarning>,
    saved: &mut Option<SavedDefault>,
) -> Result<Prepared, LaunchFailure> {
    let LaunchPorts {
        env,
        files,
        defaults,
        view,
        cache,
    } = *ports;
    let role = req.role;
    let edit = Edit {
        role,
        expected: None,
        change: Change::First(version.clone()),
    };
    let commit = commit_default(&edit, env, files, defaults, view, cache, source);
    warnings.extend(commit.warnings);
    let candidate = Selection {
        role,
        version: version.clone(),
        source: SelectionSource::UserDefault {
            file: crate::selection::user_config(&env.config_home),
        },
    };
    let (selection, entry) = match commit.result {
        Ok(Committed {
            saved: Saved::Published(publication),
            entry,
            overriding: _,
        }) => {
            *saved = Some(SavedDefault {
                role,
                version,
                publication,
            });
            (candidate, entry.expect("a saved version is held"))
        }
        Ok(Committed {
            saved: Saved::FirstLost(winner),
            entry,
            overriding: _,
        }) => (winner, entry.expect("the winner is held")),
        Err(CommitError::Default(error)) => {
            return Err(LaunchFailure::Save {
                role,
                version,
                error: Box::new(error),
            });
        }
        Err(CommitError::Ready(error)) => return Err(unready(error, candidate, env).into()),
        Err(CommitError::Winner { winner, cause }) => {
            return Err(unready(cause, *winner, env).into());
        }
    };
    let release = Release {
        role,
        version: selection.version.clone(),
        target: env.target,
    };
    Ok(handoff(selection, &release, entry, req, env)?)
}

/// A management command: inspects or changes which component releases are selected and cached.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Management {
    /// Name the executable an ordinary invocation of the role would run.
    Which(Role),
    /// Report the local inventory of one role or of every role, or, with `available`, the
    /// releases published for one role.
    List { role: Option<Role>, available: bool },
    /// Set or clear one role's user default.
    Use { role: Role, choice: Choice },
    /// Report the effective selection of every role and whether its entry is installed.
    Current,
    /// Move one role's user default, or every role's, to the latest stable release, or, with
    /// `check`, only report whether there is a newer one.
    Update { role: Option<Role>, check: bool },
    /// Remove an exact cached release.
    Uninstall(Role, Version),
}

/// What `use` does to a role's user default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Choice {
    /// Save the exact version `wanted` names.
    Set(Wanted),
    /// Remove the default.
    Clear,
}

impl Management {
    /// The role the command is about, or `None` when it is about every role.
    pub fn role(&self) -> Option<Role> {
        match self {
            Self::Which(role) => Some(*role),
            Self::List { role, .. } => *role,
            Self::Use { role, .. } => Some(*role),
            Self::Current => None,
            Self::Update { role, .. } => *role,
            Self::Uninstall(role, _) => Some(*role),
        }
    }

    /// The verb of the command's failure lines.
    pub fn action(&self) -> &'static str {
        match self {
            Self::Which(_) => "locate",
            Self::List { .. } => "list",
            Self::Use { .. } => "use",
            Self::Current => "inspect",
            Self::Update { .. } => "update",
            Self::Uninstall(..) => "uninstall",
        }
    }
}

/// The absolute executable an ordinary invocation of `role` would hand over to, as dispatch
/// names it.
///
/// Reads only the effective selection through `files` and holds its entry through `view` just
/// long enough to check it, exactly as [`prepare_dispatch`] does; the guard is dropped before
/// returning, so the path is an observation, not a lease. Nothing is fetched, installed, written
/// or run, and an unselected role is a failure rather than a first run.
pub fn which(
    role: Role,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    view: &dyn CacheView,
) -> Result<PathBuf, DispatchError> {
    let request = DispatchRequest {
        role,
        args: Vec::new(),
    };
    let Prepared {
        request,
        selection: _,
        entry,
    } = prepare_dispatch(request, env, files, view)?;
    drop(entry);
    Ok(request.executable)
}

/// Whether a listed version is cached, by one inspection of its entry.
#[derive(Debug)]
pub enum Installation {
    Installed,
    /// No entry is published for it.
    Missing,
    /// The entry is there and cannot be used, or could not be read.
    Invalid(CacheError),
}

/// One version of a role's local inventory, with the default and the effective selection
/// attached independently.
#[derive(Debug)]
pub struct LocalRow {
    pub version: Version,
    pub installation: Installation,
    /// The user default names this version, whether or not it is the effective one.
    pub default: bool,
    /// The source of the effective selection, when it names this version.
    pub selected: Option<SelectionSource>,
}

/// A role's local inventory: its rows in descending version order.
#[derive(Debug)]
pub struct Listing {
    pub rows: Vec<LocalRow>,
    /// Some file selects a version of the role.
    pub selected: bool,
    /// The cache holds at least one entry of the role for this target, usable or not.
    pub installed: bool,
}

/// Why a role's local inventory could not be listed.
#[derive(Debug, thiserror::Error)]
pub enum ListError {
    #[error(transparent)]
    Selection(DispatchError),
    #[error(transparent)]
    Cache(CacheError),
}

/// One role of a [`list_local`] report.
#[derive(Debug)]
pub struct RoleInventory {
    pub role: Role,
    pub listing: Result<Listing, ListError>,
}

/// The local inventory of `role`, or of every role in role order: workspace, hub, runner.
///
/// One [`ViewFiles`] over `files` serves every role, so each selection file is read at most once
/// for the whole report. Per role, the union of the cached entries of `env.target`, the
/// effective version and the default is inspected once per version. The default is never
/// inferred from the winner. A failed role keeps no rows and does not stop the others. Nothing
/// is fetched, installed, held, written or run.
pub fn list_local(
    role: Option<Role>,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    view: &dyn CacheView,
) -> Vec<RoleInventory> {
    let observed = ViewFiles::new(files);
    let roles = match role {
        Some(role) => vec![role],
        None => Role::ALL.to_vec(),
    };
    roles
        .into_iter()
        .map(|role| RoleInventory {
            role,
            listing: inventory(role, observed.role(role, env), env, view),
        })
        .collect()
}

fn inventory(
    role: Role,
    seen: RoleView,
    env: &DispatchEnv,
    view: &dyn CacheView,
) -> Result<Listing, ListError> {
    let effective = seen.effective.map_err(ListError::Selection)?;
    let default = seen.default.map_err(ListError::Selection)?;
    let cached = view
        .versions(&env.cache_home, role, env.target)
        .map_err(ListError::Cache)?;
    let installed = !cached.is_empty();
    let mut versions = cached;
    versions.extend(effective.iter().map(|s| s.version.clone()));
    versions.extend(default.iter().cloned());
    versions.sort_by(|a, b| compare_versions(b, a));
    versions.dedup();
    let rows = versions
        .into_iter()
        .map(|version| {
            let release = Release {
                role,
                version,
                target: env.target,
            };
            LocalRow {
                installation: inspection(view, &env.cache_home, &release),
                default: default.as_ref() == Some(&release.version),
                selected: effective
                    .as_ref()
                    .filter(|s| s.version == release.version)
                    .map(|s| s.source.clone()),
                version: release.version,
            }
        })
        .collect();
    Ok(Listing {
        rows,
        selected: effective.is_some(),
        installed,
    })
}

fn inspection(view: &dyn CacheView, home: &Path, release: &Release) -> Installation {
    match view.inspect(home, release) {
        Ok(Entry::Ready(_)) => Installation::Installed,
        Ok(Entry::Absent) => Installation::Missing,
        Ok(Entry::Invalid(fault)) => Installation::Invalid(CacheError::Invalid(fault)),
        Err(error) => Installation::Invalid(error),
    }
}

/// One role's effective selection, as [`current`] observes it.
#[derive(Debug)]
pub enum Current {
    /// No file selects a version; the first online invocation resolves one.
    Unselected,
    /// The winning selection and one inspection of its entry.
    Selected {
        selection: Selection,
        installation: Installation,
    },
}

/// One role of a [`current`] report.
#[derive(Debug)]
pub struct RoleCurrent {
    pub role: Role,
    /// Why the effective selection could not be read, when it could not.
    pub current: Result<Current, DispatchError>,
}

/// The effective selection of every role in role order, and the state of its cached entry.
///
/// One [`ViewFiles`] over `files` serves every role, and only the effective selection is
/// resolved, so a default hidden by a pin or a directory selection is never read. Only the
/// selected version's entry is inspected. A failed role does not stop the others. Nothing is
/// fetched, installed, held, written or run.
pub fn current(
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    view: &dyn CacheView,
) -> Vec<RoleCurrent> {
    let observed = ViewFiles::new(files);
    Role::ALL
        .into_iter()
        .map(|role| RoleCurrent {
            role,
            current: observed
                .effective(role, env)
                .map(|selection| match selection {
                    None => Current::Unselected,
                    Some(selection) => {
                        let release = Release {
                            role,
                            version: selection.version.clone(),
                            target: env.target,
                        };
                        Current::Selected {
                            installation: inspection(view, &env.cache_home, &release),
                            selection,
                        }
                    }
                }),
        })
        .collect()
}

/// One published release of a [`list_available`] report.
#[derive(Debug)]
pub struct AvailableRow {
    pub published: Published,
    /// `Missing` when no entry of it is cached.
    pub installation: Installation,
}

impl AvailableRow {
    /// A release flagged as a prerelease or whose version has a prerelease suffix.
    pub fn is_prerelease(&self) -> bool {
        self.published.prerelease || self.published.version.as_str().contains('-')
    }
}

/// Why the published releases of a role could not be listed.
#[derive(Debug, thiserror::Error)]
pub enum AvailableError {
    #[error(transparent)]
    Discovery(DiscoveryError),
    #[error(transparent)]
    Cache(CacheError),
}

/// The releases of `role` published for `target`, in descending version order, each annotated
/// by local inspection.
///
/// Reads `catalog` once and the cache under `cache_home`; no selection file is read. Only the
/// versions both published and enumerated in the cache are inspected, once each. A `None`
/// catalog is offline access, which fails. No asset is requested and nothing is written.
pub fn list_available(
    role: Role,
    target: &'static str,
    cache_home: &Path,
    catalog: Option<&dyn ReleaseCatalog>,
    view: &dyn CacheView,
) -> Result<Vec<AvailableRow>, AvailableError> {
    let catalog = catalog.ok_or(AvailableError::Discovery(DiscoveryError::OfflineCatalog))?;
    let mut published = catalog
        .releases(role, target)
        .map_err(|error| AvailableError::Discovery(DiscoveryError::Catalog(error)))?;
    sort_published(&mut published);
    let cached = view
        .versions(cache_home, role, target)
        .map_err(AvailableError::Cache)?;
    Ok(published
        .into_iter()
        .map(|published| {
            let installation = if cached.contains(&published.version) {
                let release = Release {
                    role,
                    version: published.version.clone(),
                    target,
                };
                inspection(view, cache_home, &release)
            } else {
                Installation::Missing
            };
            AvailableRow {
                published,
                installation,
            }
        })
        .collect())
}

/// A user default that [`use_default`] or [`update_defaults`] saved or cleared.
#[derive(Debug)]
pub struct DefaultWrite {
    /// How the publication went: `Unchanged` when the file already said so.
    pub publication: Publication,
    /// The pin or directory choice that hides the default, read under the configuration lock.
    pub overriding: Option<Selection>,
}

/// Why a change to one role's user default changed nothing.
#[derive(Debug, thiserror::Error)]
pub enum ChangeError {
    /// A selection the change depends on could not be read.
    #[error(transparent)]
    Selection(DispatchError),
    #[error(transparent)]
    Discovery(DiscoveryError),
    #[error(transparent)]
    Commit(CommitError),
}

/// What [`use_default`] came to.
pub struct UseReport {
    pub role: Role,
    pub target: &'static str,
    /// The exact version to save, once known; `None` for a clear or a failed discovery.
    pub version: Option<Version>,
    pub result: Result<DefaultWrite, ChangeError>,
    /// The warning of every fetch committed on the way, however the change ended.
    pub warnings: Vec<FetchWarning>,
}

/// Sets or clears the user default of `role`, and nothing else.
///
/// Both the effective selection and the default are observed first; either failing to read
/// stops the change before any discovery or acquisition. `latest` reads the catalog once and
/// never consults the cache to guess; offline it fails without a request. A set version is
/// held, fetching it only when absent and only online, before the configuration is locked, and
/// the change commits only if the default is still the one observed. Only an exact version is
/// ever stored. No pin or directory file is written, and no release is removed.
#[allow(clippy::too_many_arguments)]
pub fn use_default(
    role: Role,
    choice: &Choice,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    defaults: &dyn UserDefaults,
    view: &dyn CacheView,
    cache: &dyn VersionCache,
    access: Access<'_>,
) -> UseReport {
    let report = |version, result| UseReport {
        role,
        target: env.target,
        version,
        result,
        warnings: Vec::new(),
    };
    let seen = ViewFiles::new(files).role(role, env);
    let observed = seen
        .effective
        .and(seen.default)
        .map_err(ChangeError::Selection);
    let expected = match observed {
        Ok(expected) => expected,
        Err(error) => return report(None, Err(error)),
    };
    let (catalog, source) = match access {
        Access::Offline => (None, None),
        Access::Online { catalog, source } => (Some(catalog), Some(source)),
    };
    let change = match choice {
        Choice::Clear => Change::Clear,
        Choice::Set(wanted) => match resolve_wanted(wanted.clone(), role, env.target, catalog) {
            Ok(version) => Change::Set(version),
            Err(error) => return report(None, Err(ChangeError::Discovery(error))),
        },
    };
    let version = change.candidate().cloned();
    let edit = Edit {
        role,
        expected,
        change,
    };
    let commit = commit_default(&edit, env, files, defaults, view, cache, source);
    UseReport {
        role,
        target: env.target,
        version,
        result: written(commit.result),
        warnings: commit.warnings,
    }
}

/// What a committed change wrote, letting go of the entry it was guarded by.
fn written(result: Result<Committed, CommitError>) -> Result<DefaultWrite, ChangeError> {
    let Committed {
        saved,
        entry,
        overriding,
    } = result.map_err(ChangeError::Commit)?;
    drop(entry);
    let publication = match saved {
        Saved::Published(publication) => publication,
        Saved::FirstLost(_) => unreachable!("only a first run can lose to a selection"),
    };
    Ok(DefaultWrite {
        publication,
        overriding,
    })
}

/// What [`update_defaults`] found or did for a role with a default.
#[derive(Debug)]
pub enum UpdateOutcome {
    /// A check found a newer stable release.
    Available { default: Version, latest: Version },
    /// No stable release is newer than the default.
    UpToDate { default: Version, latest: Version },
    /// The default now names the newer release.
    Updated {
        default: Version,
        latest: Version,
        write: DefaultWrite,
    },
}

/// One role of an [`UpdateReport`].
pub struct RoleUpdate {
    pub role: Role,
    /// The newer release chosen to save; `None` for a check, and before one is chosen.
    pub candidate: Option<Version>,
    pub result: Result<UpdateOutcome, ChangeError>,
    /// The warning of every fetch committed on the way, however the update ended.
    pub warnings: Vec<FetchWarning>,
}

/// What [`update_defaults`] came to.
pub struct UpdateReport {
    /// The role asked for, or `None` when every role was.
    pub role: Option<Role>,
    pub check: bool,
    pub target: &'static str,
    /// In role order, every requested role that has a default, and every one whose default
    /// could not be read. Empty when each of them reads as having none.
    pub roles: Vec<RoleUpdate>,
}

/// Moves the user default of `role`, or of every role, to the latest stable release, or with
/// `check` only reports whether there is a newer one.
///
/// Every requested role is observed through one [`ViewFiles`] before the first discovery, and
/// that default is the role's baseline, whatever selection is effective. A role without one is
/// skipped without discovery, even if its effective selection cannot be read. A role fails when
/// its default cannot be read, or when it has one and its effective selection cannot be read.
/// A check reads the selections and the catalog alone. Otherwise only a strictly newer stable
/// release is acquired and committed through [`commit_default`], and only if the default is
/// still the baseline, which is also reread before a role is reported up to date. Roles are
/// independent, in role order: no guard or lock spans two of them, and one failing stops no
/// other. No release is removed.
#[allow(clippy::too_many_arguments)]
pub fn update_defaults(
    role: Option<Role>,
    check: bool,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    defaults: &dyn UserDefaults,
    view: &dyn CacheView,
    cache: &dyn VersionCache,
    access: Access<'_>,
) -> UpdateReport {
    let (catalog, source) = match access {
        Access::Offline => (None, None),
        Access::Online { catalog, source } => (Some(catalog), Some(source)),
    };
    let requested = match role {
        Some(role) => vec![role],
        None => Role::ALL.to_vec(),
    };
    let observed = ViewFiles::new(files);
    let seen: Vec<_> = requested
        .into_iter()
        .map(|role| (role, observed.role(role, env)))
        .collect();
    let roles = seen
        .into_iter()
        .filter_map(|(role, seen)| {
            let default = seen.default.transpose()?;
            let mut candidate = None;
            let mut warnings = Vec::new();
            let result = (|| {
                let default = default.map_err(ChangeError::Selection)?;
                seen.effective.map_err(ChangeError::Selection)?;
                let latest =
                    latest_stable(catalog, role, env.target).map_err(ChangeError::Discovery)?;
                let newer = supersedes(&latest, &default);
                if check {
                    return Ok(if newer {
                        UpdateOutcome::Available { default, latest }
                    } else {
                        UpdateOutcome::UpToDate { default, latest }
                    });
                }
                if !newer {
                    unchanged(role, &default, env, files)?;
                    return Ok(UpdateOutcome::UpToDate { default, latest });
                }
                candidate = Some(latest.clone());
                let edit = Edit {
                    role,
                    expected: Some(default.clone()),
                    change: Change::Upgrade(latest.clone()),
                };
                let commit = commit_default(&edit, env, files, defaults, view, cache, source);
                warnings = commit.warnings;
                let write = written(commit.result)?;
                Ok(UpdateOutcome::Updated {
                    default,
                    latest,
                    write,
                })
            })();
            Some(RoleUpdate {
                role,
                candidate,
                result,
                warnings,
            })
        })
        .collect();
    UpdateReport {
        role,
        check,
        target: env.target,
        roles,
    }
}

/// Whether the latest stable release replaces `default`: only a strictly newer one does.
fn supersedes(latest: &Version, default: &Version) -> bool {
    compare_versions(latest, default).is_gt()
}

/// Rereads the default of `role`, which has to be `expected` still. Takes no lock and writes
/// nothing.
fn unchanged(
    role: Role,
    expected: &Version,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
) -> Result<(), ChangeError> {
    let default = ViewFiles::new(files)
        .role(role, env)
        .default
        .map_err(ChangeError::Selection)?;
    if default.as_ref() != Some(expected) {
        return Err(ChangeError::Commit(DefaultError::Stale.into()));
    }
    Ok(())
}

/// The dispatch failure of an entry that could not be held.
fn unheld(cause: CacheError, selection: &Selection, env: &DispatchEnv) -> DispatchError {
    let selection = selection.clone();
    let dir = entry_dir(
        &env.cache_home,
        selection.role,
        &selection.version,
        env.target,
    );
    match cause {
        CacheError::Missing => DispatchError::NotCached { selection, dir },
        CacheError::Invalid(EntryFault::Manifest(reason)) => DispatchError::InvalidManifest {
            selection,
            file: dir.join("component.toml"),
            reason,
        },
        CacheError::Invalid(EntryFault::Handoff(handoff)) => {
            DispatchError::IncompatibleHandoff { selection, handoff }
        }
        cause => DispatchError::Cache { selection, cause },
    }
}

#[derive(Debug)]
pub enum Entry {
    Absent,
    Ready(PathBuf),
    Invalid(EntryFault),
}

#[derive(Debug, thiserror::Error)]
pub enum EntryFault {
    #[error("invalid manifest: {0}")]
    Manifest(String),
    #[error("unsupported handoff {0}")]
    Handoff(u32),
    #[error("unusable executable {}", .0.display())]
    Executable(PathBuf),
    #[error("unsafe entry path {}", .0.display())]
    UnsafePath(PathBuf),
}

#[derive(Debug, thiserror::Error)]
pub enum CacheError {
    #[error("cache entry is missing")]
    Missing,
    #[error("invalid cache entry: {0}")]
    Invalid(#[source] EntryFault),
    #[error("cache entry changed")]
    Changed,
    #[error("cache entry busy: {}", .0.display())]
    Busy(PathBuf),
    #[error("cache I/O at {path}: {error}", path = .0.display(), error = .1)]
    Io(PathBuf, #[source] io::Error),
}

pub trait CacheView {
    fn versions(
        &self,
        home: &Path,
        role: Role,
        target: &'static str,
    ) -> Result<Vec<Version>, CacheError>;
    fn inspect(&self, home: &Path, release: &Release) -> Result<Entry, CacheError>;
    fn hold(&self, home: &Path, release: &Release) -> Result<Box<dyn HeldEntry>, CacheError>;
}

/// A held entry keeps its adapter's operating-system handles alive until dropped.
pub trait HeldEntry {
    fn release(&self) -> &Release;
    fn executable(&self) -> &Path;
    /// Read only this entry's manifest, using the checked bytes under this guard. Other paths
    /// must not be readable through this view.
    fn manifest(&self) -> &dyn ConfigFiles;
}

pub trait Retirement {
    fn begin(&self, home: &Path, release: &Release) -> Result<Box<dyn Removal>, CacheError>;
}

pub trait Removal {
    /// Whether another spelling names the same version directory. No directory is created.
    fn same_version_dir(&self, version: &Version) -> Result<bool, CacheError>;
    /// Detach at the rename commit point. Unchanged means the entry was absent. A sync failure
    /// after rename is CommittedWithWarning, never an error that suggests removal was rejected.
    fn detach(&mut self) -> Result<Publication, CacheError>;
    /// Finish cleanup under the guard; a failed cleanup is reported as CleanupPending.
    fn finish(self: Box<Self>) -> Result<Removed, CacheError>;
}

#[derive(Debug)]
pub enum Removed {
    Absent,
    Detached,
    CleanupPending(PathBuf, io::Error),
}

/// The result of retirement, including any warning after its commit point.
pub struct UninstallReport {
    pub role: Role,
    pub version: Version,
    pub result: Result<Removed, UninstallError>,
    pub warning: Option<(PathBuf, io::Error)>,
}

#[derive(Debug, thiserror::Error)]
pub enum UninstallError {
    #[error(transparent)]
    Cache(#[from] CacheError),
    #[error(transparent)]
    Default(#[from] DefaultError),
    #[error("release is protected by a selection")]
    Protected {
        effective: Option<Selection>,
        default: Option<PathBuf>,
    },
}

/// Retire only after checking both selection sources under the defaults lock.
pub fn uninstall(
    role: Role,
    version: &Version,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    defaults: &dyn UserDefaults,
    retirement: &dyn Retirement,
) -> UninstallReport {
    let mut warning = None;
    let result = (|| {
        let release = Release {
            role,
            version: version.clone(),
            target: env.target,
        };
        let mut removal = retirement.begin(&env.cache_home, &release)?;
        let locked = defaults.lock(&env.config_home, &env.cache_home)?;
        let content = locked.read()?;
        let fresh = ViewFiles::with_user_file(files, &env.config_home, content).role(role, env);
        let effective = fresh.effective.map_err(DefaultError::Invalid)?;
        let default = fresh.default.map_err(DefaultError::Invalid)?;
        let alias = |selected: Option<&Version>| -> Result<bool, CacheError> {
            match selected {
                Some(selected)
                    if selected != version
                        && selected.as_str().eq_ignore_ascii_case(version.as_str()) =>
                {
                    removal.same_version_dir(selected)
                }
                _ => Ok(false),
            }
        };
        let effective_alias = alias(effective.as_ref().map(|s| &s.version))?;
        let default_alias = alias(default.as_ref())?;
        judge_retirement(
            RoleView {
                effective: Ok(effective),
                default: Ok(default),
            },
            version,
            &env.config_home,
            effective_alias,
            default_alias,
        )?;
        if let Publication::CommittedWithWarning(path, error) = removal.detach()? {
            warning = Some((path, error));
        }
        drop(locked);
        removal.finish().map_err(Into::into)
    })();
    UninstallReport {
        role,
        version: version.clone(),
        result,
        warning,
    }
}

/// Judge both loaded selections using the adapter's version-directory alias observations.
fn judge_retirement(
    fresh: RoleView,
    version: &Version,
    config_home: &Path,
    effective_alias: bool,
    default_alias: bool,
) -> Result<(), UninstallError> {
    let effective = fresh
        .effective
        .map_err(DefaultError::Invalid)?
        .filter(|selection| selection.version == *version || effective_alias);
    let default = fresh
        .default
        .map_err(DefaultError::Invalid)?
        .filter(|selected| selected == version || default_alias)
        .map(|_| config_home.join("winter").join("config.toml"));
    if effective.is_some() || default.is_some() {
        Err(UninstallError::Protected { effective, default })
    } else {
        Ok(())
    }
}

pub trait UserDefaults {
    fn lock(
        &self,
        config_home: &Path,
        cache_home: &Path,
    ) -> Result<Box<dyn LockedDefaults>, DefaultError>;
}

pub trait LockedDefaults {
    /// Reread relative to the locked directory; reject unsafe or invalid targets and preserve
    /// the original bytes. Return None only when the user configuration is absent.
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError>;
    /// Errors are pre-commit failures; a post-commit sync failure is a publication warning.
    fn store(
        &mut self,
        role: Role,
        expected: Option<&Version>,
        next: Option<&Version>,
    ) -> Result<Publication, DefaultError>;
}

#[derive(Debug, thiserror::Error)]
pub enum DefaultError {
    #[error("invalid defaults: {0}")]
    Invalid(#[source] DispatchError),
    #[error("unsafe defaults path {}", .0.display())]
    UnsafePath(PathBuf),
    #[error("defaults changed")]
    Stale,
    #[error("defaults busy: {}", .0.display())]
    Busy(PathBuf),
    #[error("defaults I/O at {path}: {error}", path = .0.display(), error = .1)]
    Io(PathBuf, #[source] io::Error),
}

#[derive(Debug)]
pub enum Publication {
    Unchanged,
    Committed,
    CommittedWithWarning(PathBuf, io::Error),
}

/// What an [`Edit`] does to a role's user default. A version is already exact.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// Save the default of a role that had no selection at all.
    First(Version),
    Set(Version),
    Clear,
    Upgrade(Version),
}

impl Change {
    /// The version this change would save, or `None` when it removes the default.
    fn candidate(&self) -> Option<&Version> {
        match self {
            Self::First(version) | Self::Set(version) | Self::Upgrade(version) => Some(version),
            Self::Clear => None,
        }
    }
}

/// A change to one role's user default, conditioned on the default the caller observed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Edit {
    pub role: Role,
    pub expected: Option<Version>,
    pub change: Change,
}

/// How a committed [`Edit`] ended.
#[derive(Debug)]
pub enum Saved {
    Published(Publication),
    /// A [`Change::First`] found the role already selected. Nothing was written.
    FirstLost(Selection),
}

/// A successful [`commit_default`].
pub struct Committed {
    pub saved: Saved,
    /// The guard over the release to launch: the candidate's, or the winner's after
    /// [`Saved::FirstLost`]. [`Change::Clear`] holds none.
    pub entry: Option<Box<dyn HeldEntry>>,
    /// The pin or directory choice that hides the default just edited.
    pub overriding: Option<Selection>,
}

/// What [`commit_default`] came to.
pub struct DefaultCommit {
    pub result: Result<Committed, CommitError>,
    /// The warning of every fetch committed on the way, in order, however the commit ended.
    pub warnings: Vec<FetchWarning>,
}

/// Why [`commit_default`] committed nothing and holds no entry.
#[derive(Debug, thiserror::Error)]
pub enum CommitError {
    #[error(transparent)]
    Default(#[from] DefaultError),
    #[error(transparent)]
    Ready(#[from] ReadyError),
    /// A [`Change::First`] found the role already selected and could not hold the winner.
    #[error("{cause}")]
    Winner {
        winner: Box<Selection>,
        #[source]
        cause: ReadyError,
    },
}

/// Commits `edit` to the user configuration, unless the selection it was based on has changed.
///
/// The candidate is held through [`ensure_ready`] before the configuration is locked, so no
/// lock spans an acquisition; [`Change::Clear`] reaches no cache port. The locked file is then
/// judged afresh. A [`Change::First`] that finds the role selected drops both guards and
/// acquires the winner instead, without writing.
pub fn commit_default(
    edit: &Edit,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    defaults: &dyn UserDefaults,
    view: &dyn CacheView,
    cache: &dyn VersionCache,
    source: Option<&dyn ReleaseSource>,
) -> DefaultCommit {
    let mut warnings = Vec::new();
    let release = |version: &Version| Release {
        role: edit.role,
        version: version.clone(),
        target: env.target,
    };
    let mut hold = |release: &Release| {
        let readiness = ensure_ready(release, &env.cache_home, view, cache, source);
        warnings.extend(readiness.warning);
        readiness.entry
    };
    let result = commit(edit, env, files, defaults, &release, &mut hold);
    DefaultCommit { result, warnings }
}

/// [`ensure_ready`] bound to its ports, collecting each fetch warning.
type Hold<'a> = dyn FnMut(&Release) -> Result<Box<dyn HeldEntry>, ReadyError> + 'a;

fn commit(
    edit: &Edit,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    defaults: &dyn UserDefaults,
    release: &dyn Fn(&Version) -> Release,
    hold: &mut Hold<'_>,
) -> Result<Committed, CommitError> {
    let candidate = edit.change.candidate().map(release);
    let entry = candidate.as_ref().map(&mut *hold).transpose()?;
    // Declared after `entry`, so every early return unlocks before it lets the entry go.
    let mut locked = defaults.lock(&env.config_home, &env.cache_home)?;
    let content = locked.read()?;
    let fresh = ViewFiles::with_user_file(files, &env.config_home, content).role(edit.role, env);
    let held = entry.as_deref().map(HeldEntry::release);
    match judge(fresh, edit, candidate.as_ref(), held)? {
        Judgement::FirstLost(winner) => {
            drop(locked);
            drop(entry);
            let entry = match hold(&release(&winner.version)) {
                Ok(entry) => entry,
                Err(cause) => {
                    let winner = Box::new(winner);
                    return Err(CommitError::Winner { winner, cause });
                }
            };
            Ok(Committed {
                saved: Saved::FirstLost(winner),
                entry: Some(entry),
                overriding: None,
            })
        }
        Judgement::Store { overriding } => {
            let publication =
                locked.store(edit.role, edit.expected.as_ref(), edit.change.candidate())?;
            drop(locked);
            Ok(Committed {
                saved: Saved::Published(publication),
                entry,
                overriding,
            })
        }
    }
}

#[derive(Debug)]
enum Judgement {
    FirstLost(Selection),
    Store { overriding: Option<Selection> },
}

/// Judges `edit` against the view read under the configuration lock. `held` is the release of
/// the guard in hand, which has to be `candidate`.
fn judge(
    fresh: RoleView,
    edit: &Edit,
    candidate: Option<&Release>,
    held: Option<&Release>,
) -> Result<Judgement, CommitError> {
    let effective = fresh.effective.map_err(DefaultError::Invalid)?;
    let default = fresh.default.map_err(DefaultError::Invalid)?;
    if matches!(edit.change, Change::First(_))
        && let Some(winner) = effective
    {
        return Ok(Judgement::FirstLost(winner));
    }
    if default != edit.expected {
        return Err(DefaultError::Stale.into());
    }
    if let Some(candidate) = candidate
        && held != Some(candidate)
    {
        return Err(ReadyError::Changed {
            release: candidate.clone(),
        }
        .into());
    }
    let overriding = effective
        .filter(|selection| !matches!(selection.source, SelectionSource::UserDefault { .. }));
    Ok(Judgement::Store { overriding })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(s: &str) -> Version {
        Version::parse(s).unwrap()
    }
    fn row(s: &str, prerelease: bool) -> Published {
        Published {
            version: version(s),
            prerelease,
        }
    }

    #[test]
    fn retirement_protects_case_variants_of_both_selections() {
        let target = version("1.2.3-RC.1");
        let selection = Selection {
            role: Role::Workspace,
            version: version("1.2.3-rc.1"),
            source: SelectionSource::Pin {
                file: "/w/.winter/config.toml".into(),
            },
        };
        for (effective, default, want_effective, want_default) in [
            (Some(selection.clone()), None, true, false),
            (None, Some(version("1.2.3-rc.1")), false, true),
            (Some(selection), Some(version("1.2.3-rc.1")), true, true),
        ] {
            let result = judge_retirement(
                RoleView {
                    effective: Ok(effective),
                    default: Ok(default),
                },
                &target,
                Path::new("/config"),
                want_effective,
                want_default,
            );
            match result {
                Err(UninstallError::Protected { effective, default }) => {
                    assert_eq!(effective.is_some(), want_effective);
                    assert_eq!(
                        default,
                        want_default.then(|| PathBuf::from("/config/winter/config.toml"))
                    );
                }
                _ => panic!("case variant must be protected"),
            }
        }
        assert!(
            judge_retirement(
                RoleView {
                    effective: Ok(None),
                    default: Ok(Some(version("1.2.3-rc.2"))),
                },
                &target,
                Path::new("/config"),
                false,
                false,
            )
            .is_ok()
        );
        for (selected, protected) in [("1.2.3-rc.1", false), ("1.2.3-RC.1", true)] {
            let result = judge_retirement(
                RoleView {
                    effective: Ok(None),
                    default: Ok(Some(version(selected))),
                },
                &target,
                Path::new("/config"),
                false,
                false,
            );
            assert_eq!(
                matches!(result, Err(UninstallError::Protected { .. })),
                protected
            );
        }
    }

    #[test]
    fn ordering_is_total_and_permutation_invariant() {
        let ascending = [
            "1.9.0",
            "1.10.0-1",
            "1.10.0-02",
            "1.10.0-2",
            "1.10.0-Z",
            "1.10.0-a",
            "1.10.0-a.1",
            "1.10.0",
            "184467440737095516160.0.0",
            "1000000000000000000000.0.0",
        ];
        let mut rows: Vec<_> = ascending.iter().rev().map(|s| row(s, false)).collect();
        sort_published(&mut rows);
        let expected: Vec<_> = rows.iter().map(|r| r.version.as_str().to_owned()).collect();
        rows.reverse();
        sort_published(&mut rows);
        assert_eq!(
            expected,
            rows.iter()
                .map(|r| r.version.as_str().to_owned())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            expected,
            ascending
                .iter()
                .rev()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            compare_versions(&version("1.0.0"), &version("1.0.0")),
            Ordering::Equal
        );
        assert!(compare_versions(&version("1.10.0"), &version("1.10.0-rc.1")).is_gt());
    }

    struct Catalog(Result<Vec<Published>, CatalogError>);
    impl ReleaseCatalog for Catalog {
        fn releases(&self, _: Role, _: &'static str) -> Result<Vec<Published>, CatalogError> {
            match &self.0 {
                Ok(rows) => Ok(rows.clone()),
                Err(_) => Err(CatalogError {
                    repository: "repo",
                    page: 1,
                    cause: CatalogFault::InvalidPage,
                }),
            }
        }
    }

    #[test]
    fn discovery_distinguishes_failure_empty_and_stable() {
        let role = Role::Workspace;
        assert!(matches!(
            latest_stable(None, role, "target"),
            Err(DiscoveryError::OfflineCatalog)
        ));
        let failed = Catalog(Err(CatalogError {
            repository: "repo",
            page: 1,
            cause: CatalogFault::InvalidPage,
        }));
        assert!(matches!(
            latest_stable(Some(&failed), role, "target"),
            Err(DiscoveryError::Catalog(_))
        ));
        let empty = Catalog(Ok(vec![row("9.0.0", true), row("8.0.0-rc.1", false)]));
        assert!(matches!(
            latest_stable(Some(&empty), role, "target"),
            Err(DiscoveryError::NoStable)
        ));
        let mut rows = vec![
            row("1.9.0", false),
            row("2.0.0", true),
            row("1.10.0", false),
        ];
        for _ in 0..rows.len() {
            let latest = latest_stable(Some(&Catalog(Ok(rows.clone()))), role, "target").unwrap();
            assert_eq!(latest, version("1.10.0"));
            assert!(compare_versions(&version("1.11.0-rc.1"), &latest).is_gt());
            rows.rotate_left(1);
        }
    }

    /// Caches `cached` of every role, records each inspection, and finds only `1.0.0` ready.
    struct Listed {
        cached: Vec<&'static str>,
        inspected: std::cell::RefCell<Vec<String>>,
    }

    impl CacheView for Listed {
        fn versions(&self, _: &Path, _: Role, _: &'static str) -> Result<Vec<Version>, CacheError> {
            Ok(self.cached.iter().map(|s| version(s)).collect())
        }
        fn inspect(&self, _: &Path, release: &Release) -> Result<Entry, CacheError> {
            let v = release.version.as_str();
            self.inspected.borrow_mut().push(v.to_owned());
            Ok(match v {
                "1.0.0" => Entry::Ready("/x".into()),
                _ if self.cached.contains(&v) => Entry::Invalid(EntryFault::Handoff(9)),
                _ => Entry::Absent,
            })
        }
        fn hold(&self, _: &Path, _: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
            panic!("a listing holds nothing")
        }
    }

    struct NoFiles;
    impl ConfigFiles for NoFiles {
        fn read(&self, _: &Path) -> io::Result<Vec<u8>> {
            Err(io::ErrorKind::NotFound.into())
        }
    }

    #[test]
    fn listings_order_versions_descending_and_inspect_each_once() {
        let env = DispatchEnv {
            cwd: "/w".into(),
            config_home: "/c".into(),
            cache_home: "/k".into(),
            target: "t",
            inherited: vec![],
        };
        let view = Listed {
            cached: vec!["1.0.0", "1.10.0", "1.9.0"],
            inspected: Default::default(),
        };
        let report = list_local(None, &env, &NoFiles, &view);
        let roles: Vec<_> = report.iter().map(|r| r.role).collect();
        assert_eq!(roles, Role::ALL);
        let listing = report[1].listing.as_ref().unwrap();
        let versions: Vec<_> = listing.rows.iter().map(|r| r.version.as_str()).collect();
        assert_eq!(versions, ["1.10.0", "1.9.0", "1.0.0"]);
        assert!(!listing.selected && listing.installed);
        assert_eq!(
            view.inspected.borrow().len(),
            9,
            "three roles, three versions each"
        );

        let view = Listed {
            cached: vec!["1.0.0"],
            inspected: Default::default(),
        };
        let catalog = Catalog(Ok(vec![
            row("1.0.0", false),
            row("2.0.0-rc.1", true),
            row("1.9.0", false),
        ]));
        let rows = list_available(Role::Hub, "t", Path::new("/k"), Some(&catalog), &view).unwrap();
        let versions: Vec<_> = rows.iter().map(|r| r.published.version.as_str()).collect();
        assert_eq!(versions, ["2.0.0-rc.1", "1.9.0", "1.0.0"]);
        assert!(matches!(rows[2].installation, Installation::Installed));
        assert!(matches!(rows[1].installation, Installation::Missing));
        assert_eq!(*view.inspected.borrow(), ["1.0.0"]);
        assert!(matches!(
            list_available(Role::Hub, "t", Path::new("/k"), None, &view),
            Err(AvailableError::Discovery(DiscoveryError::OfflineCatalog))
        ));
    }

    #[test]
    fn update_takes_only_a_strictly_newer_stable_release() {
        let newer = |latest: &str, default: &str| supersedes(&version(latest), &version(default));
        assert!(newer("1.10.0", "1.9.0"));
        assert!(newer("2.0.0", "2.0.0-rc.1"), "stable beats its own RC");
        assert!(!newer("2.0.0", "2.0.0"));
        assert!(!newer("2.0.0", "2.1.0-rc.1"), "never a downgrade");
    }

    /// Serves `.0` as the user configuration under `/c`, and no other file.
    struct UserFile(&'static str);
    impl ConfigFiles for UserFile {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            if path == Path::new("/c/winter/config.toml") {
                return Ok(self.0.into());
            }
            Err(io::ErrorKind::NotFound.into())
        }
    }

    /// The ports a check never reaches.
    struct Unreached;
    impl UserDefaults for Unreached {
        fn lock(&self, _: &Path, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
            panic!("a check locks nothing")
        }
    }
    impl VersionCache for Unreached {
        fn install(
            &self,
            _: &Release,
            _: &Path,
            _: &dyn ReleaseSource,
        ) -> Result<InstallOutcome, InstallError> {
            panic!("a check installs nothing")
        }
    }
    impl ReleaseSource for Unreached {
        fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
            panic!("a check acquires nothing")
        }
        fn download(&self, _: &Release, _: &mut dyn io::Write) -> Result<String, SourceError> {
            panic!("a check acquires nothing")
        }
    }

    #[test]
    fn update_keeps_a_default_the_catalog_does_not_list_as_the_baseline() {
        let env = DispatchEnv {
            cwd: "/w".into(),
            config_home: "/c".into(),
            cache_home: "/k".into(),
            target: "t",
            inherited: vec![],
        };
        let catalog = Catalog(Ok(vec![row("1.0.0", false), row("1.5.0", false)]));
        let view = Listed {
            cached: vec![],
            inspected: Default::default(),
        };
        let checked = |user: &'static str| {
            let access = Access::Online {
                catalog: &catalog,
                source: &Unreached,
            };
            let report = update_defaults(
                Some(Role::Hub),
                true,
                &env,
                &UserFile(user),
                &Unreached,
                &view,
                &Unreached,
                access,
            );
            report.roles.into_iter().next().unwrap().result.unwrap()
        };
        assert!(matches!(
            checked("[versions]\nhub = \"1.7.0\"\n"),
            UpdateOutcome::UpToDate { default, latest }
                if default == version("1.7.0") && latest == version("1.5.0")
        ));
        assert!(matches!(
            checked("[versions]\nhub = \"1.4.0\"\n"),
            UpdateOutcome::Available { default, .. } if default == version("1.4.0")
        ));
    }

    #[test]
    fn facade_errors_preserve_context_and_sources() {
        use std::error::Error;
        let error = DiscoveryError::Catalog(CatalogError {
            repository: "winter-repo",
            page: 7,
            cause: CatalogFault::Source(SourceError::MalformedChecksum { url: "url".into() }),
        });
        assert!(error.to_string().contains("winter-repo, page 7"));
        let catalog = error.source().unwrap();
        let fault = catalog.source().unwrap();
        assert!(fault.source().unwrap().to_string().contains("url"));
        let io = CacheError::Io("/cache".into(), io::Error::other("disk"));
        assert!(io.to_string().contains("/cache"));
        assert_eq!(io.source().unwrap().to_string(), "disk");
        let default = DefaultError::Io("/config".into(), io::Error::other("disk"));
        assert!(default.to_string().contains("/config"));
        assert_eq!(default.source().unwrap().to_string(), "disk");
    }

    #[test]
    fn a_guard_over_anything_but_the_candidate_is_refused() {
        let candidate = Release {
            role: Role::Hub,
            version: version("2.0.0"),
            target: "target",
        };
        let edit = Edit {
            role: Role::Hub,
            expected: None,
            change: Change::Set(version("2.0.0")),
        };
        let judged = |held: Option<&Release>| {
            let fresh = RoleView {
                effective: Ok(None),
                default: Ok(None),
            };
            judge(fresh, &edit, Some(&candidate), held)
        };
        assert!(matches!(
            judged(Some(&candidate)),
            Ok(Judgement::Store { overriding: None })
        ));
        let others = [
            Release {
                role: Role::Runner,
                ..candidate.clone()
            },
            Release {
                version: version("2.0.1"),
                ..candidate.clone()
            },
            Release {
                target: "other",
                ..candidate.clone()
            },
        ];
        for held in others.iter().map(Some).chain([None]) {
            assert!(matches!(
                judged(held),
                Err(CommitError::Ready(ReadyError::Changed { release })) if release == candidate
            ));
        }
    }
}
