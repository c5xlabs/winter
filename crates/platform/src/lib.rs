//! Winter platform: command routing, reply rendering, version resolution, cached-component
//! dispatch, component installation, legacy launch, process replacement and launch contracts for
//! the `winter` executable.
//!
//! The platform's effects are [`UnixProcess`] process replacement, [`terminate_by_signal`], the
//! [`HostFiles`] adapter, which reads configuration files, component manifests and legacy
//! sources, [`HostVersionCache`], which fetches, unpacks and publishes cached component releases,
//! the [`GitHubReleases`] adapter, which fetches release files over HTTPS from release hosts,
//! [`HostUserDefaults`], which locks, edits and publishes the user's default versions, and three private legacy adapters: the venv adapter, which holds the lease and sync stamp of
//! the legacy CLI's environment, the uv synchronizer, and the bootstrap write of an absent
//! workspace configuration. [`HostLegacySetup`] composes the legacy ones. Everything else
//! performs no I/O and reads nothing from the process: callers pass argument vectors, an
//! executable identity and captured inputs. [`classify`] routes a command line to a [`Route`],
//! whose foundation [`Request`] is answered with a [`Reply`]. [`release_access`] derives whether
//! dispatch and install may contact a release source, and [`xdg_homes`] the directories they
//! read, from a captured environment, and
//! [`capture_failure_reply`] and [`install_capture_failure_reply`] render a [`CaptureError`].
//! [`note_closed_standard_streams`], run at load, lets a replacement hand over closed the standard
//! streams the executable inherited closed.
//!
//! [`run_install`] installs a named or every selected release through the [`VersionCache`] and
//! [`ReleaseSource`] ports, and [`HostVersionCache`] and [`GitHubReleases`] are their host
//! adapters; [`ReleaseFork`] binds one named request to the repository it is rehearsed from, and
//! [`OfflineSource`] refuses every fetch of an offline invocation. An [`InstallTarget`] that
//! names one role and no exact version is resolved by [`install_resolved`], from the effective
//! selection or through the [`ReleaseCatalog`], and installed as a named release is; every
//! selected role is the walk of [`run_install`].
//! [`install_reply`], [`rehearsal_reply`] and [`invalid_release_repo_reply`] render the outcome.
//!
//! [`resolve_wanted`] turns a [`Wanted`] version into an exact one through the [`ReleaseCatalog`]
//! port, and [`ensure_ready`] holds a validated entry of one release through the [`CacheView`],
//! [`VersionCache`] and [`ReleaseSource`] ports. [`commit_default`] saves or removes a role's
//! user default through the [`UserDefaults`] port, holding the entry of the version it saves.
//! [`prepare_dispatch`] builds a [`Prepared`] handoff from a held entry, so a component is run
//! only while its checked entry is held; [`run_dispatch`] takes a [`ConfigFiles`] alone and
//! holds nothing. [`which`] answers a [`Management::Which`] request with the executable that
//! dispatch would run, holding its entry only while it checks it; [`which_reply`],
//! [`manage_failure_reply`] and [`manage_capture_failure_reply`] render its outcome.
//! [`list_local`] answers a local [`Management::List`] from one shared observation of the
//! selection files and one inspection per cached version, and [`list_available`] from the
//! [`ReleaseCatalog`] and the cache alone; [`inventory_reply`] and [`available_reply`] render
//! them. [`use_default`] answers a [`Management::Use`] by observing the role's selections, then
//! holding and committing one exact default, or clearing it, through [`commit_default`];
//! [`use_reply`] renders it. [`update_defaults`] answers a [`Management::Update`] by comparing
//! each observed default with the latest stable release, committing only a newer one;
//! [`update_reply`] renders it.
//! [`prepare_run`] builds the handoff of a [`RunRequest`] to an exact release through
//! [`ensure_ready`], reading no selection; [`fetch_warning_notice`] renders its fetch warning.
//! [`prepare_launch`] builds the handoff of an ordinary component invocation: it acquires only the
//! selected release through [`ensure_ready`] or, online with no selection, saves the latest stable
//! release as the user default through [`commit_default`] first; [`launch_notice`] renders what
//! it fetched and saved, and [`group_failure_reply`] a [`LaunchFailure`].
//!
//! The [`Process`], [`ConfigFiles`], [`LegacySetup`], [`VersionCache`] and [`ReleaseSource`]
//! ports, [`resolve`], [`prepare`], [`prepare_dispatch`], [`run_dispatch`],
//! [`dispatch_failure_reply`], [`run_install`], [`install_resolved`] and the capture, dispatch,
//! install and legacy launch contracts exist in every configuration:
//!
//! ```
//! use winter_platform::{
//!     Access, Bound, CaptureError, ConfigFiles, DispatchEnv, DispatchError, DispatchRequest, ExecRequest,
//!     GitHubReleases, HostFiles, HostLegacySetup, HostVersionCache, InstallError, InstallFailure,
//!     InstallOutcome, InstallReport, InstallRequest, InstallScope, InstallTarget, InvalidOffline,
//!     InvalidReleaseRepo, LegacyEnv, LegacyError, LegacyRequest, LegacySetup, Limits,
//!     OFFLINE_VARIABLE, OfflineSource, Prepared, Process, Release, ReleaseAccess, ReleaseFork,
//!     ReleaseSource, Resolution, Role, RoleResult, Selection, SelectionSource, SourceError, UnixProcess,
//!     Version, VersionCache, VersionError, XdgHomes, capture_failure_reply, dispatch_failure_reply,
//!     install_capture_failure_reply, install_reply, invalid_offline_reply,
//!     invalid_release_repo_reply, install_resolved, legacy_failure_reply,
//!     note_closed_standard_streams, prepare,
//!     prepare_dispatch, rehearsal_reply, release_access, resolve, run_dispatch, run_install,
//!     run_legacy, standard_stream_was_closed, terminate_by_signal, xdg_homes,
//! };
//! ```
#![cfg_attr(
    not(feature = "dev-sample"),
    doc = "\nProduction builds do not contain the sample handoff:\n\n```compile_fail\nuse winter_platform::run_sample;\n```"
)]

mod capture;
mod cli;
mod dispatch;
mod exec_image;
mod install;
mod legacy;
mod process;
#[cfg(feature = "dev-sample")]
mod sample;
mod selection;
#[cfg(test)]
mod test_gate;
mod versions;

pub use capture::{
    CaptureError, InvalidOffline, OFFLINE_VARIABLE, ReleaseAccess, XdgHomes, capture_failure_reply,
    install_capture_failure_reply, invalid_offline_reply, manage_capture_failure_reply,
    release_access, xdg_homes,
};
#[cfg(feature = "dev-sample")]
pub use cli::launch_failure_reply;
pub use cli::{
    Classification, CliIdentity, Control, Guide, Reply, Request, Route, UsageError,
    available_reply, classify, control_reply, current_reply, dispatch_failure_reply,
    fetch_warning_notice, group_failure_reply, install_reply, invalid_release_repo_reply,
    inventory_reply, launch_notice, legacy_failure_reply, manage_failure_reply, rehearsal_reply,
    uninstall_reply, update_reply, usage_reply, use_reply, which_reply,
};
pub use dispatch::{
    DispatchEnv, DispatchError, DispatchRequest, Role, Selection, SelectionSource, prepare,
    replace_selected, resolve, run_dispatch,
};
pub use install::{
    Bound, GitHubReleases, HostVersionCache, InstallError, InstallFailure, InstallOutcome,
    InstallReport, InstallRequest, InstallScope, InstallTarget, InvalidReleaseRepo, Limits,
    OfflineSource, Release, ReleaseFork, ReleaseSource, RoleResult, SourceError, VersionCache,
    run_install,
};
pub use legacy::{HostLegacySetup, LegacyEnv, LegacyError, LegacyRequest, LegacySetup, run_legacy};
pub use process::{
    ExecRequest, Process, UnixProcess, note_closed_standard_streams, standard_stream_was_closed,
    terminate_by_signal,
};
#[cfg(feature = "dev-sample")]
pub use sample::{LaunchError, SAMPLE_PATH_ENV, SampleRequest, run_sample};
pub use selection::{ConfigFiles, HostFiles, RoleView, Version, VersionError, ViewFiles};
pub use versions::{
    Access, AvailableError, AvailableRow, CacheError, CacheView, CatalogError, CatalogFault,
    Change, ChangeError, Choice, CommitError, Committed, Current, DefaultCommit, DefaultError,
    DefaultWrite, DiscoveryError, Dispatched, Edit, Entry, EntryFault, FetchWarning, HeldEntry,
    HostUserDefaults, Installation, Launch, LaunchFailure, ListError, Listing, LocalRow,
    LockedDefaults, Management, Prepared, Publication, Published, Readiness, ReadyError,
    ReleaseCatalog, Removal, Removed, Resolution, Retirement, RoleCurrent, RoleInventory,
    RoleUpdate, RunRequest, Saved, SavedDefault, UninstallError, UninstallReport, UpdateOutcome,
    UpdateReport, UseReport, UserDefaults, Wanted, commit_default, compare_versions, current,
    ensure_ready, install_resolved, latest_stable, list_available, list_local, prepare_dispatch,
    prepare_launch, prepare_run, resolve_wanted, sort_published, uninstall, update_defaults,
    use_default, which,
};
