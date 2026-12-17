//! Installing component releases: contracts, the version-cache and release-source ports, the
//! rehearsal binding of one request to a fork, and the walk over the selected roles.

mod cache;

use std::ffi::{OsStr, OsString};
use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

mod github;

pub use github::GitHubReleases;

use crate::dispatch::{DispatchEnv, DispatchError, Role, Selection, resolve};
use crate::selection::{ConfigFiles, Version, ViewFiles};
use crate::versions::{DiscoveryError, Wanted};

pub use cache::HostVersionCache;

/// One component release to install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub role: Role,
    pub version: Version,
    /// The target triple of this launcher.
    pub target: &'static str,
}

/// What a command line asks to install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallTarget {
    /// Every role that has a selection.
    SelectedRoles,
    /// The version selected for one role, or the latest when none is.
    Effective(Role),
    /// The version of one role that the command line names.
    Named(Role, Wanted),
}

/// One explicitly named release, as [`ReleaseFork::for_request`] binds it to a rehearsal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallRequest {
    /// The one release named on the command line. `None` names none, so no fork applies.
    pub release: Option<(Role, Version)>,
}

/// The variable that names the repository `role` is rehearsed from.
pub(crate) fn repo_variable(role: Role) -> String {
    format!("WINTER_{}_RELEASE_REPO", role.name().to_ascii_uppercase())
}

/// A request's release repository replaced by a fork, for one rehearsal.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReleaseFork {
    role: Role,
    repository: String,
}

impl ReleaseFork {
    /// The fork `inherited` names for the role of an explicitly named release.
    ///
    /// Only that role's variable is read, and nothing is when the request names no release. Its
    /// whole value must be `owner/repo`, which is stored lowercased.
    pub fn for_request(
        request: &InstallRequest,
        inherited: &[(OsString, OsString)],
    ) -> Result<Option<Self>, InvalidReleaseRepo> {
        let Some((role, _)) = request.release else {
            return Ok(None);
        };
        let key = repo_variable(role);
        let Some((_, value)) = inherited
            .iter()
            .find(|(name, _)| name.as_os_str() == OsStr::new(&key))
        else {
            return Ok(None);
        };
        let repository = value
            .to_str()
            .filter(|value| is_repository(value))
            .ok_or(InvalidReleaseRepo { role })?
            .to_ascii_lowercase();
        Ok(Some(Self { role, repository }))
    }

    pub fn role(&self) -> Role {
        self.role
    }

    /// The lowercased `owner/repo`.
    pub fn repository(&self) -> &str {
        &self.repository
    }

    /// The cache home of this fork under `base`, apart from the official one and every other
    /// fork's.
    pub fn cache_home(&self, base: &Path) -> PathBuf {
        base.join("winter/rehearsals").join(&self.repository)
    }
}

/// Whether `value` is a GitHub `owner/repo` and nothing else.
fn is_repository(value: &str) -> bool {
    let Some((owner, repository)) = value.split_once('/') else {
        return false;
    };
    // Hyphens only between letters and digits, one at a time.
    let owner_is_valid = owner.len() <= 39
        && owner
            .split('-')
            .all(|part| !part.is_empty() && part.bytes().all(|byte| byte.is_ascii_alphanumeric()));
    let repository_is_valid = (1..=100).contains(&repository.len())
        && !matches!(repository, "." | "..")
        && repository
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-'));
    owner_is_valid && repository_is_valid
}

/// A rehearsal variable whose value is not `owner/repo`. The value is not kept, since it may
/// hold credentials.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{} must be owner/repo", repo_variable(.role.to_owned()))]
pub struct InvalidReleaseRepo {
    role: Role,
}

impl InvalidReleaseRepo {
    pub(crate) fn role(&self) -> Role {
        self.role
    }
}

/// How much of a release [`run_install`] is asked for.
#[derive(Debug)]
pub enum InstallScope {
    /// The one named release; no selection file is read.
    Release(Role, Version),
    /// Every role that has a selection, as dispatch from this environment would resolve it.
    Selected(DispatchEnv),
}

/// How a release came to be in the cache.
#[derive(Debug)]
pub enum InstallOutcome {
    Fetched {
        /// Why the published entry may not be durable yet; the install still succeeded.
        sync_warning: Option<io::Error>,
    },
    AlreadyPresent,
}

/// The bounds on fetching and unpacking one release.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Limits {
    /// Downloaded bytes of the archive.
    pub archive: u64,
    /// Decoded tar bytes.
    pub extracted: u64,
    /// The xz dictionary and decoder state.
    pub decoder_memory: u64,
    /// Resolving and connecting to a host.
    pub connect: Duration,
    /// The longest wait for the next bytes of one read.
    pub stall: Duration,
    /// Waiting for another install of the same release.
    pub lock_wait: Duration,
    /// The pause between attempts to take that lock.
    pub lock_poll: Duration,
}

impl Limits {
    pub const DEFAULT: Limits = Limits {
        archive: 512 << 20,
        extracted: 1 << 30,
        decoder_memory: 256 << 20,
        connect: Duration::from_secs(10),
        stall: Duration::from_secs(30),
        lock_wait: Duration::from_secs(300),
        lock_poll: Duration::from_millis(100),
    };
}

/// Port: fetches a release's published files.
pub trait ReleaseSource {
    /// The published SHA-256 of the release's archive.
    fn checksum(&self, release: &Release) -> Result<[u8; 32], SourceError>;

    /// Streams at most [`Limits::archive`] bytes of the archive into `into`. Returns the
    /// requested archive URL, never a signed redirect URL.
    fn download(&self, release: &Release, into: &mut dyn io::Write) -> Result<String, SourceError>;
}

/// Port: holds installed releases.
pub trait VersionCache {
    /// Makes `release` a valid entry under `cache_home`, fetching it from `source` only when it
    /// is absent.
    fn install(
        &self,
        release: &Release,
        cache_home: &Path,
        source: &dyn ReleaseSource,
    ) -> Result<InstallOutcome, InstallError>;
}

/// The limit a fetch reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bound {
    Connect,
    Stall,
    Size,
}

/// Why a release source could not supply a file.
#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    /// The effective repository, a fork included, has no such release.
    #[error("no such release in {repository}")]
    UnknownVersion { repository: String },
    /// The release exists and has no archive for the target.
    #[error("no archive for the target in {repository}")]
    NotPublishedForTarget { repository: String },
    #[error("network failure for {url}: {detail}")]
    Network {
        /// The requested URL, or the variable naming a base or proxy that cannot be used.
        url: String,
        /// What went wrong, naming the bound reached.
        detail: String,
        bound: Option<Bound>,
    },
    #[error("malformed checksum at {url}")]
    MalformedChecksum { url: String },
    /// The invocation is offline, so no release source may be contacted.
    #[error("release access is offline")]
    Offline,
}

/// The source of an offline invocation: it refuses every request before any connection, so an
/// absent release is reported without a fetch and without staging anything.
#[derive(Clone, Copy, Debug, Default)]
pub struct OfflineSource;

impl ReleaseSource for OfflineSource {
    fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
        Err(SourceError::Offline)
    }

    fn download(&self, _: &Release, _: &mut dyn io::Write) -> Result<String, SourceError> {
        Err(SourceError::Offline)
    }
}

/// Why a release could not be installed. It displays as the cause alone, without the release
/// the diagnostic already names.
#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("{}", source_cause(.release, .cause))]
    Source {
        release: Release,
        cause: SourceError,
    },
    #[error("checksum mismatch for {url}")]
    ChecksumMismatch { release: Release, url: String },
    #[error("not a usable component: {reason}")]
    Unusable { release: Release, reason: String },
    #[error(
        "{} needs a newer winter: it declares handoff {declared}; this winter supports {supported}",
        newer_subject(.entry.as_deref())
    )]
    NeedsNewerWinter {
        release: Release,
        /// The cached entry that declares it, or `None` for a release being fetched.
        entry: Option<PathBuf>,
        declared: u32,
        supported: u32,
    },
    /// An entry that is there and fails the shared entry check.
    #[error("cache entry {} is invalid ({reason}); remove it to fetch it again", dir.display())]
    InvalidEntry {
        release: Release,
        dir: PathBuf,
        reason: String,
    },
    /// An entry whose path the shared entry check will not walk, such as through a link.
    #[error(
        "cache entry {} is invalid (unsafe entry path {}); move {} aside, without deleting \
         anything it points to, to fetch it again",
        dir.display(),
        path.display(),
        path.display()
    )]
    UnsafeEntry {
        release: Release,
        dir: PathBuf,
        /// The link, or whatever else stands where a directory or file belongs.
        path: PathBuf,
    },
    #[error(
        "another install of this release held {} for {} s",
        lock.display(),
        Limits::DEFAULT.lock_wait.as_secs()
    )]
    LockTimeout { release: Release, lock: PathBuf },
    /// A local filesystem failure.
    #[error("cannot write {}: {cause}", path.display())]
    Cache {
        release: Release,
        path: PathBuf,
        cause: io::Error,
    },
}

/// The causes that name the release come from it; the others are the source's own.
fn source_cause(release: &Release, cause: &SourceError) -> String {
    let version = release.version.as_str();
    match cause {
        SourceError::UnknownVersion { repository } => {
            format!("no release v{version} in {repository}")
        }
        SourceError::NotPublishedForTarget { repository } => format!(
            "release v{version} in {repository} has no archive for {}",
            release.target
        ),
        SourceError::Offline => format!("v{version} is not cached and {cause}"),
        SourceError::Network { .. } | SourceError::MalformedChecksum { .. } => cause.to_string(),
    }
}

fn newer_subject(entry: Option<&Path>) -> String {
    match entry {
        Some(dir) => format!("cache entry {}", dir.display()),
        None => "release".to_owned(),
    }
}

/// What became of one role.
#[derive(Debug)]
pub struct RoleResult {
    pub role: Role,
    /// `None` when no version was resolved: the role's selection file was invalid, or the latest
    /// release could not be discovered.
    pub version: Option<Version>,
    pub result: Result<InstallOutcome, InstallFailure>,
}

/// Why a role was not installed.
#[derive(Debug)]
pub enum InstallFailure {
    Install(InstallError),
    /// [`DispatchError::InvalidConfig`] from resolving a selected role.
    Config(DispatchError),
    /// The latest release of `role` on `target` could not be discovered.
    Discovery {
        role: Role,
        target: &'static str,
        error: DiscoveryError,
    },
}

/// The outcome of [`run_install`].
#[derive(Debug)]
pub struct InstallReport {
    /// In role order; empty when nothing was selected.
    pub results: Vec<RoleResult>,
    /// Every file searched, when no role had a selection and none failed.
    pub unselected: Option<Vec<PathBuf>>,
    /// The selection that still names another version after an explicit latest install.
    /// [`run_install`] never sets it.
    pub still_selected: Option<Selection>,
}

/// Installs the releases `scope` asks for into `cache_home` through `cache`.
///
/// A named release reads no file. The selected roles are resolved as dispatch resolves them,
/// reading only through `files`; a role whose selection file is invalid or whose install fails
/// does not stop the roles after it, and a role without a selection has no result.
pub fn run_install(
    scope: InstallScope,
    target: &'static str,
    cache_home: &Path,
    files: &dyn ConfigFiles,
    cache: &dyn VersionCache,
    source: &dyn ReleaseSource,
) -> InstallReport {
    let install = |role: Role, version: Version| {
        let release = Release {
            role,
            version,
            target,
        };
        let result = cache
            .install(&release, cache_home, source)
            .map_err(InstallFailure::Install);
        RoleResult {
            role,
            version: Some(release.version),
            result,
        }
    };
    let env = match scope {
        InstallScope::Release(role, version) => {
            return InstallReport {
                results: vec![install(role, version)],
                unselected: None,
                still_selected: None,
            };
        }
        InstallScope::Selected(env) => env,
    };
    let mut results = Vec::new();
    let mut searched = Vec::new();
    // One observation, so the roles never disagree about a file they share.
    let view = ViewFiles::new(files);
    for role in Role::ALL {
        match resolve(role, &env, &view) {
            Ok(selection) => results.push(install(role, selection.version)),
            Err(DispatchError::NoSelection {
                searched: consulted,
                ..
            }) => {
                for file in consulted {
                    if !searched.contains(&file) {
                        searched.push(file);
                    }
                }
            }
            Err(error) => results.push(RoleResult {
                role,
                version: None,
                result: Err(InstallFailure::Config(error)),
            }),
        }
    }
    let unselected = results.is_empty().then_some(searched);
    InstallReport {
        results,
        unselected,
        still_selected: None,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    fn version() -> Version {
        Version::parse("1.9.2").unwrap()
    }

    fn named(role: Role) -> InstallRequest {
        InstallRequest {
            release: Some((role, version())),
        }
    }

    fn entries(entries: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        entries
            .iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }

    const VARIABLES: [(Role, &str); 3] = [
        (Role::Workspace, "WINTER_WORKSPACE_RELEASE_REPO"),
        (Role::Hub, "WINTER_HUB_RELEASE_REPO"),
        (Role::Runner, "WINTER_RUNNER_RELEASE_REPO"),
    ];

    fn hub_fork(value: OsString) -> Result<Option<ReleaseFork>, InvalidReleaseRepo> {
        let inherited = [("WINTER_HUB_RELEASE_REPO".into(), value)];
        ReleaseFork::for_request(&named(Role::Hub), &inherited)
    }

    #[test]
    fn each_role_reads_only_its_own_variable() {
        let inherited = entries(&[
            ("WINTER_WORKSPACE_RELEASE_REPO", "a/workspace"),
            ("WINTER_HUB_RELEASE_REPO", "a/hub"),
            ("WINTER_RUNNER_RELEASE_REPO", "a/runner"),
        ]);
        for (role, variable) in VARIABLES {
            assert_eq!(repo_variable(role), variable);
            let fork = ReleaseFork::for_request(&named(role), &inherited)
                .unwrap()
                .unwrap();
            assert_eq!(fork.role(), role);
            assert_eq!(fork.repository(), format!("a/{}", role.name()));
        }
    }

    #[test]
    fn an_absent_key_or_an_unnamed_release_is_no_fork() {
        let others = entries(&[
            ("WINTER_WORKSPACE_RELEASE_REPO", "not a repository"),
            ("WINTER_RUNNER_RELEASE_REPO", "https://example.com/a/b"),
            ("WINTER_RELEASE_REPO", "a/b"),
            ("WINTER_FLEET_RELEASE_REPO", "a/b"),
            ("winter_hub_release_repo", "a/b"),
        ]);
        assert_eq!(
            ReleaseFork::for_request(&named(Role::Hub), &others),
            Ok(None)
        );
        let malformed: Vec<_> = VARIABLES
            .iter()
            .map(|&(_, variable)| (variable.into(), "not a repository".into()))
            .collect();
        let unnamed = InstallRequest { release: None };
        assert_eq!(ReleaseFork::for_request(&unnamed, &malformed), Ok(None));
    }

    #[test]
    fn names_are_lowercased_and_each_fork_has_its_own_cache_home() {
        let longest = format!("{}/{}", "o".repeat(39), "r".repeat(100));
        for (value, stored) in [
            ("Example/Fleet-Fork", "example/fleet-fork"),
            ("a/b", "a/b"),
            ("a-1-b/..._-x", "a-1-b/..._-x"),
            ("a/.github", "a/.github"),
            (&longest, &longest),
        ] {
            let fork = hub_fork(value.into()).unwrap().unwrap();
            assert_eq!(fork.repository(), stored);
            assert_eq!(
                fork.cache_home(Path::new("/cache")),
                Path::new("/cache/winter/rehearsals").join(stored)
            );
        }
        let home = |value: &str| {
            hub_fork(value.into())
                .unwrap()
                .unwrap()
                .cache_home(Path::new("/cache"))
        };
        assert_eq!(home("A/Fork"), home("a/fork"));
        assert_ne!(home("a/fork"), home("b/fork"));
        assert_ne!(home("a/fork"), home("a/other"));
        // The official repository is apart from the official cache too.
        assert_eq!(
            home("c5xlabs/winter-fleet"),
            Path::new("/cache/winter/rehearsals/c5xlabs/winter-fleet")
        );
    }

    #[test]
    fn a_value_that_is_not_owner_and_repository_is_refused_without_echoing_it() {
        let long_owner = format!("{}/r", "o".repeat(40));
        let long_repository = format!("o/{}", "r".repeat(101));
        let mut values: Vec<OsString> = [
            "",
            "owner",
            "owner/",
            "/repo",
            "/",
            &long_owner,
            &long_repository,
            "-owner/repo",
            "owner-/repo",
            "ow--ner/repo",
            "ow_ner/repo",
            "ow.ner/repo",
            "owner/.",
            "owner/..",
            "../repo",
            "./repo",
            "owner/repo/",
            "owner/repo/extra",
            "owner//repo",
            "https://github.com/owner/repo",
            "github.com/owner/repo",
            "git@github.com:owner/repo",
            "user:secret@owner/repo",
            "owner/repo?ref=main",
            "owner/repo#main",
            "owner/re%70o",
            " owner/repo",
            "owner/repo ",
            "owner/repo\n",
            "owner\\repo",
            "\u{f6}wner/repo",
            "owner/r\u{e9}po",
        ]
        .map(OsString::from)
        .to_vec();
        values.push(OsString::from_vec(b"owner/re\xffpo".to_vec()));
        for value in values {
            let error = hub_fork(value.clone()).unwrap_err();
            assert_eq!(
                error.to_string(),
                "WINTER_HUB_RELEASE_REPO must be owner/repo",
                "{value:?}"
            );
        }
    }

    #[test]
    fn default_limits_hold_the_archive_and_download_bounds() {
        assert_eq!(
            Limits::DEFAULT,
            Limits {
                archive: 512 * 1024 * 1024,
                extracted: 1024 * 1024 * 1024,
                decoder_memory: 256 * 1024 * 1024,
                connect: Duration::from_secs(10),
                stall: Duration::from_secs(30),
                lock_wait: Duration::from_secs(300),
                lock_poll: Duration::from_millis(100),
            }
        );
    }

    #[test]
    fn the_offline_source_refuses_both_files_and_writes_nothing() {
        let release = Release {
            role: Role::Hub,
            version: version(),
            target: "test-target",
        };
        assert!(matches!(
            OfflineSource.checksum(&release),
            Err(SourceError::Offline)
        ));
        let mut sink = Vec::new();
        assert!(matches!(
            OfflineSource.download(&release, &mut sink),
            Err(SourceError::Offline)
        ));
        assert!(sink.is_empty());
    }

    #[test]
    fn each_install_error_displays_its_cause() {
        let release = || Release {
            role: Role::Runner,
            version: version(),
            target: "test-target",
        };
        let fetch = |cause| InstallError::Source {
            release: release(),
            cause,
        };
        let repository = || "example/fleet-fork".to_owned();
        let url = || "https://example.com/a.tar.xz".to_owned();
        let newer = |entry| InstallError::NeedsNewerWinter {
            release: release(),
            entry,
            declared: 2,
            supported: 1,
        };
        for (error, cause) in [
            (
                fetch(SourceError::UnknownVersion {
                    repository: repository(),
                }),
                "no release v1.9.2 in example/fleet-fork",
            ),
            (
                fetch(SourceError::NotPublishedForTarget {
                    repository: repository(),
                }),
                "release v1.9.2 in example/fleet-fork has no archive for test-target",
            ),
            (
                fetch(SourceError::Network {
                    url: url(),
                    detail: "no bytes for 30 s".to_owned(),
                    bound: Some(Bound::Stall),
                }),
                "network failure for https://example.com/a.tar.xz: no bytes for 30 s",
            ),
            (
                fetch(SourceError::MalformedChecksum { url: url() }),
                "malformed checksum at https://example.com/a.tar.xz",
            ),
            (
                fetch(SourceError::Offline),
                "v1.9.2 is not cached and release access is offline",
            ),
            (
                InstallError::ChecksumMismatch {
                    release: release(),
                    url: url(),
                },
                "checksum mismatch for https://example.com/a.tar.xz",
            ),
            (
                InstallError::Unusable {
                    release: release(),
                    reason: "no `handoff`".to_owned(),
                },
                "not a usable component: no `handoff`",
            ),
            (
                newer(None),
                "release needs a newer winter: it declares handoff 2; this winter supports 1",
            ),
            (
                newer(Some("/cache/entry".into())),
                "cache entry /cache/entry needs a newer winter: it declares handoff 2; \
                 this winter supports 1",
            ),
            (
                InstallError::InvalidEntry {
                    release: release(),
                    dir: "/cache/entry".into(),
                    reason: "no manifest".to_owned(),
                },
                "cache entry /cache/entry is invalid (no manifest); remove it to fetch it again",
            ),
            (
                InstallError::UnsafeEntry {
                    release: release(),
                    dir: "/cache/role/entry".into(),
                    path: "/cache/role".into(),
                },
                "cache entry /cache/role/entry is invalid (unsafe entry path /cache/role); move \
                 /cache/role aside, without deleting anything it points to, to fetch it again",
            ),
            (
                InstallError::LockTimeout {
                    release: release(),
                    lock: "/cache/entry.lock".into(),
                },
                "another install of this release held /cache/entry.lock for 300 s",
            ),
            (
                InstallError::Cache {
                    release: release(),
                    path: "/cache/entry".into(),
                    cause: io::Error::other("disk full"),
                },
                "cannot write /cache/entry: disk full",
            ),
        ] {
            assert_eq!(error.to_string(), cause);
        }
    }
}
