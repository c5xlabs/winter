use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;
use winter_platform::{
    CacheError, CacheView, CatalogError, CatalogFault, Change, CommitError, Committed, ConfigFiles,
    DefaultCommit, DefaultError, DiscoveryError, DispatchEnv, DispatchError, DispatchRequest, Edit,
    Entry, EntryFault, HeldEntry, InstallError, InstallOutcome, LockedDefaults, Prepared,
    Publication, Published, Readiness, ReadyError, Release, ReleaseCatalog, ReleaseSource, Removal,
    Removed, Retirement, Role, Saved, SelectionSource, SourceError, UninstallError,
    UninstallReport, UserDefaults, Version, VersionCache, Wanted, commit_default, ensure_ready,
    prepare_dispatch, resolve_wanted, uninstall, uninstall_reply,
};

use super::MemoryFiles;

struct Files;
impl ConfigFiles for Files {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if path == Path::new("/entry/component.toml") {
            Ok(b"manifest".to_vec())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "outside entry manifest",
            ))
        }
    }
}
struct Guard {
    release: Release,
    drops: Rc<Cell<usize>>,
}
impl Drop for Guard {
    fn drop(&mut self) {
        self.drops.set(self.drops.get() + 1);
    }
}
impl HeldEntry for Guard {
    fn release(&self) -> &Release {
        &self.release
    }
    fn executable(&self) -> &Path {
        Path::new("/entry/executable")
    }
    fn manifest(&self) -> &dyn ConfigFiles {
        &Files
    }
}
struct View(Rc<Cell<usize>>);
impl CacheView for View {
    fn versions(&self, _: &Path, _: Role, _: &'static str) -> Result<Vec<Version>, CacheError> {
        Ok(vec![])
    }
    fn inspect(&self, _: &Path, _: &Release) -> Result<Entry, CacheError> {
        Ok(Entry::Absent)
    }
    fn hold(&self, _: &Path, release: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        Ok(Box::new(Guard {
            release: release.clone(),
            drops: self.0.clone(),
        }))
    }
}
struct RemovalGuard(Rc<Cell<usize>>, bool);
impl Drop for RemovalGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
impl Removal for RemovalGuard {
    fn same_version_dir(&self, _: &Version) -> Result<bool, CacheError> {
        Ok(false)
    }
    fn detach(&mut self) -> Result<Publication, CacheError> {
        if self.1 {
            return Ok(Publication::Unchanged);
        }
        self.1 = true;
        Ok(Publication::CommittedWithWarning(
            "/entry".into(),
            io::Error::other("sync"),
        ))
    }
    fn finish(self: Box<Self>) -> Result<Removed, CacheError> {
        Ok(Removed::Detached)
    }
}
impl Retirement for View {
    fn begin(&self, _: &Path, _: &Release) -> Result<Box<dyn Removal>, CacheError> {
        Ok(Box::new(RemovalGuard(self.0.clone(), false)))
    }
}
struct Defaults(
    Rc<Cell<usize>>,
    Rc<RefCell<Option<Vec<u8>>>>,
    Rc<Cell<bool>>,
);
struct DefaultGuard(
    Rc<Cell<usize>>,
    Rc<RefCell<Option<Vec<u8>>>>,
    Rc<Cell<bool>>,
);
impl Drop for DefaultGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
impl UserDefaults for Defaults {
    fn lock(&self, _: &Path, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        Ok(Box::new(DefaultGuard(
            self.0.clone(),
            self.1.clone(),
            self.2.clone(),
        )))
    }
}
impl LockedDefaults for DefaultGuard {
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError> {
        if self.2.get() {
            return Err(DefaultError::UnsafePath("/config".into()));
        }
        Ok(self.1.borrow().clone())
    }
    fn store(
        &mut self,
        _: Role,
        _: Option<&Version>,
        next: Option<&Version>,
    ) -> Result<Publication, DefaultError> {
        if next.is_none() {
            return Err(DefaultError::Stale);
        }
        Ok(Publication::CommittedWithWarning(
            PathBuf::from("/config"),
            io::Error::other("sync"),
        ))
    }
}

#[test]
fn facade_guards_and_publication() {
    let drops = Rc::new(Cell::new(0));
    let view = View(drops.clone());
    let read_only: &dyn CacheView = &view;
    let release = Release {
        role: Role::Workspace,
        version: Version::parse("1.0.0").unwrap(),
        target: "target",
    };
    assert!(
        read_only
            .versions(Path::new("/"), release.role, release.target)
            .unwrap()
            .is_empty()
    );
    let held = read_only.hold(Path::new("/"), &release).unwrap();
    assert_eq!(held.release(), &release);
    assert_eq!(held.executable(), Path::new("/entry/executable"));
    assert_eq!(
        held.manifest()
            .read(Path::new("/entry/component.toml"))
            .unwrap(),
        b"manifest"
    );
    assert_eq!(
        held.manifest()
            .read(Path::new("/other"))
            .unwrap_err()
            .kind(),
        io::ErrorKind::PermissionDenied
    );
    drop(held);
    let mut removal = view.begin(Path::new("/"), &release).unwrap();
    assert!(matches!(
        removal.detach(),
        Ok(Publication::CommittedWithWarning(_, _))
    ));
    assert!(matches!(removal.detach(), Ok(Publication::Unchanged)));
    assert!(matches!(removal.finish(), Ok(Removed::Detached)));
    let bytes = Rc::new(RefCell::new(Some(b"first".to_vec())));
    let unsafe_target = Rc::new(Cell::new(false));
    let mut locked = Defaults(drops.clone(), bytes.clone(), unsafe_target.clone())
        .lock(Path::new("/"), Path::new("/cache"))
        .unwrap();
    assert_eq!(locked.read().unwrap(), Some(b"first".to_vec()));
    *bytes.borrow_mut() = Some(b"second".to_vec());
    assert_eq!(locked.read().unwrap(), Some(b"second".to_vec()));
    unsafe_target.set(true);
    assert!(matches!(locked.read(), Err(DefaultError::UnsafePath(_))));
    assert!(matches!(
        locked.store(release.role, None, Some(&release.version)),
        Ok(Publication::CommittedWithWarning(_, _))
    ));
    assert!(matches!(
        locked.store(release.role, None, None),
        Err(DefaultError::Stale)
    ));
    drop(locked);
    assert_eq!(drops.get(), 3);
}

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn release() -> Release {
    Release {
        role: Role::Hub,
        version: version("2.0.0"),
        target: "target",
    }
}

#[derive(Clone, Copy)]
enum Listing {
    Fails,
    Releases(&'static [(&'static str, bool)]),
}

struct Catalog {
    listing: Listing,
    reads: Cell<usize>,
}

impl Catalog {
    fn new(listing: Listing) -> Self {
        Self {
            listing,
            reads: Cell::new(0),
        }
    }
}

impl ReleaseCatalog for Catalog {
    fn releases(&self, role: Role, target: &'static str) -> Result<Vec<Published>, CatalogError> {
        assert_eq!((role, target), (Role::Hub, "target"));
        self.reads.set(self.reads.get() + 1);
        match self.listing {
            Listing::Fails => Err(CatalogError {
                repository: "repository",
                page: 2,
                cause: CatalogFault::RepositoryUnavailable,
            }),
            Listing::Releases(rows) => Ok(rows
                .iter()
                .map(|&(text, prerelease)| Published {
                    version: version(text),
                    prerelease,
                })
                .collect()),
        }
    }
}

#[test]
fn an_exact_request_never_reads_the_catalog() {
    let catalog = Catalog::new(Listing::Fails);
    for access in [None, Some(&catalog as &dyn ReleaseCatalog)] {
        let resolved = resolve_wanted(Wanted::Exact(version("1.0.0")), Role::Hub, "target", access);
        assert_eq!(resolved.unwrap(), version("1.0.0"));
    }
    assert_eq!(catalog.reads.get(), 0);
}

#[test]
fn a_latest_request_reads_one_catalog_and_names_one_winner_or_why_not() {
    let latest = |catalog: Option<&Catalog>| {
        resolve_wanted(
            Wanted::Latest,
            Role::Hub,
            "target",
            catalog.map(|catalog| catalog as &dyn ReleaseCatalog),
        )
    };
    assert!(matches!(latest(None), Err(DiscoveryError::OfflineCatalog)));

    let failed = Catalog::new(Listing::Fails);
    assert!(matches!(
        latest(Some(&failed)),
        Err(DiscoveryError::Catalog(CatalogError { page: 2, .. }))
    ));
    let empty = Catalog::new(Listing::Releases(&[]));
    assert!(matches!(
        latest(Some(&empty)),
        Err(DiscoveryError::NoStable)
    ));
    let complete = Catalog::new(Listing::Releases(&[
        ("1.9.0", false),
        ("1.10.0", false),
        ("3.0.0", true),
        ("2.0.0-rc.1", false),
    ]));
    assert_eq!(latest(Some(&complete)).unwrap(), version("1.10.0"));
    for catalog in [failed, empty, complete] {
        assert_eq!(catalog.reads.get(), 1);
    }
}

#[derive(Clone, Copy)]
enum Seen {
    Absent,
    Ready,
    Handoff,
    Manifest,
    Unreadable,
}

#[derive(Clone, Copy, PartialEq)]
enum Holding {
    Succeeds,
    Missing,
    Changed,
    Busy,
    Other,
}

#[derive(Clone, Copy)]
enum Installing {
    Publishes { warns: bool },
    AlreadyPresent,
    Fails(Failure),
}

#[derive(Clone, Copy, Debug)]
enum Failure {
    NoChecksum,
    Mismatch,
}

/// One scripted cache behind both ports, recording every call with the release it names.
struct Scripted {
    seen: Seen,
    installing: Installing,
    holding: Holding,
    calls: RefCell<Vec<(&'static str, Release)>>,
    drops: Rc<Cell<usize>>,
}

impl Scripted {
    fn new(seen: Seen, installing: Installing, holding: Holding) -> Self {
        Self {
            seen,
            installing,
            holding,
            calls: RefCell::default(),
            drops: Rc::default(),
        }
    }

    fn record(&self, call: &'static str, release: &Release) {
        self.calls.borrow_mut().push((call, release.clone()));
    }

    /// Acquires [`release`], asserting that no other release reached a port.
    fn ready(&self, online: bool) -> Readiness {
        let source: Option<&dyn ReleaseSource> = if online { Some(&Untouched) } else { None };
        let readiness = ensure_ready(&release(), Path::new("/cache"), self, self, source);
        for (_, named) in self.calls.borrow().iter() {
            assert_eq!(named, &release());
        }
        readiness
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.borrow().iter().map(|(call, _)| *call).collect()
    }
}

/// The scripted cache never fetches, so the source is only ever handed over.
struct Untouched;

impl ReleaseSource for Untouched {
    fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
        panic!("only the installer reads the source")
    }
    fn download(&self, _: &Release, _: &mut dyn io::Write) -> Result<String, SourceError> {
        panic!("only the installer reads the source")
    }
}

impl CacheView for Scripted {
    fn versions(&self, _: &Path, _: Role, _: &'static str) -> Result<Vec<Version>, CacheError> {
        panic!("acquisition enumerates nothing")
    }
    fn inspect(&self, _: &Path, release: &Release) -> Result<Entry, CacheError> {
        self.record("inspect", release);
        match self.seen {
            Seen::Absent => Ok(Entry::Absent),
            Seen::Ready => Ok(Entry::Ready("/entry/executable".into())),
            Seen::Handoff => Ok(Entry::Invalid(EntryFault::Handoff(2))),
            Seen::Manifest => Ok(Entry::Invalid(EntryFault::Manifest("torn".into()))),
            Seen::Unreadable => Err(CacheError::Io("/entry".into(), io::Error::other("denied"))),
        }
    }
    fn hold(&self, _: &Path, release: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        self.record("hold", release);
        let mut held = release.clone();
        match self.holding {
            Holding::Succeeds => {}
            Holding::Missing => return Err(CacheError::Missing),
            Holding::Changed => return Err(CacheError::Changed),
            Holding::Busy => return Err(CacheError::Busy("/entry".into())),
            Holding::Other => held.version = version("1.0.0"),
        }
        Ok(Box::new(Guard {
            release: held,
            drops: self.drops.clone(),
        }))
    }
}

impl VersionCache for Scripted {
    fn install(
        &self,
        release: &Release,
        _: &Path,
        _: &dyn ReleaseSource,
    ) -> Result<InstallOutcome, InstallError> {
        self.record("install", release);
        match self.installing {
            Installing::Publishes { warns } => Ok(InstallOutcome::Fetched {
                sync_warning: warns.then(|| io::Error::other("parent sync")),
            }),
            Installing::AlreadyPresent => Ok(InstallOutcome::AlreadyPresent),
            Installing::Fails(Failure::NoChecksum) => Err(InstallError::Source {
                release: release.clone(),
                cause: SourceError::UnknownVersion {
                    repository: "repository".into(),
                },
            }),
            Installing::Fails(Failure::Mismatch) => Err(InstallError::ChecksumMismatch {
                release: release.clone(),
                url: "url".into(),
            }),
        }
    }
}

const PUBLISHES: Installing = Installing::Publishes { warns: false };

#[test]
fn a_ready_entry_only_needs_a_hold() {
    for online in [false, true] {
        let cache = Scripted::new(Seen::Ready, PUBLISHES, Holding::Succeeds);
        let readiness = cache.ready(online);
        let held = readiness.entry.ok().unwrap();
        assert_eq!(held.release(), &release());
        assert!(readiness.warning.is_none());
        assert_eq!(cache.calls(), ["inspect", "hold"]);
        assert_eq!(cache.drops.get(), 0);
        drop(held);
        assert_eq!(cache.drops.get(), 1);
    }
}

#[test]
fn offline_absence_names_the_missing_release() {
    let cache = Scripted::new(Seen::Absent, PUBLISHES, Holding::Succeeds);
    let error = cache.ready(false).entry.err().unwrap();
    assert!(matches!(&error, ReadyError::Missing { release: named } if *named == release()));
    assert_eq!(error.to_string(), "hub 2.0.0 is not cached");
    assert_eq!(cache.calls(), ["inspect"]);
}

#[test]
fn a_faulty_entry_reaches_neither_the_installer_nor_a_hold() {
    for seen in [Seen::Handoff, Seen::Manifest, Seen::Unreadable] {
        for online in [false, true] {
            let cache = Scripted::new(seen, PUBLISHES, Holding::Succeeds);
            let Err(ReadyError::Cache { cause, .. }) = cache.ready(online).entry else {
                panic!("a faulty entry is refused");
            };
            assert!(match seen {
                Seen::Handoff => matches!(cause, CacheError::Invalid(EntryFault::Handoff(2))),
                Seen::Manifest => matches!(cause, CacheError::Invalid(EntryFault::Manifest(_))),
                _ => matches!(cause, CacheError::Io(..)),
            });
            assert_eq!(cache.calls(), ["inspect"]);
        }
    }
}

#[test]
fn an_online_miss_installs_once_and_holds_the_same_release() {
    for installing in [PUBLISHES, Installing::AlreadyPresent] {
        let cache = Scripted::new(Seen::Absent, installing, Holding::Succeeds);
        let readiness = cache.ready(true);
        assert!(readiness.entry.is_ok());
        assert!(readiness.warning.is_none());
        assert_eq!(cache.calls(), ["inspect", "install", "hold"]);
    }
}

#[test]
fn a_failed_install_is_reported_and_holds_nothing() {
    for failure in [Failure::NoChecksum, Failure::Mismatch] {
        let cache = Scripted::new(Seen::Absent, Installing::Fails(failure), Holding::Succeeds);
        let readiness = cache.ready(true);
        let Err(ReadyError::Install(error)) = readiness.entry else {
            panic!("{failure:?} fails the acquisition");
        };
        assert!(match failure {
            Failure::NoChecksum => matches!(error, InstallError::Source { .. }),
            Failure::Mismatch => matches!(error, InstallError::ChecksumMismatch { .. }),
        });
        assert!(readiness.warning.is_none());
        assert_eq!(cache.calls(), ["inspect", "install"]);
    }
}

#[test]
fn an_entry_lost_before_its_hold_asks_for_a_retry() {
    for (seen, calls) in [
        (Seen::Ready, &["inspect", "hold"][..]),
        (Seen::Absent, &["inspect", "install", "hold"][..]),
    ] {
        for holding in [Holding::Missing, Holding::Changed, Holding::Other] {
            let cache = Scripted::new(seen, PUBLISHES, holding);
            let error = cache.ready(true).entry.err().unwrap();
            assert!(matches!(error, ReadyError::Changed { .. }));
            assert_eq!(
                error.to_string(),
                "cache entry for hub 2.0.0 changed; retry"
            );
            assert_eq!(cache.calls(), calls);
            // A guard over another release is released, not handed on.
            assert_eq!(cache.drops.get(), usize::from(holding == Holding::Other));
        }
        let busy = Scripted::new(seen, PUBLISHES, Holding::Busy);
        assert!(matches!(
            busy.ready(true).entry,
            Err(ReadyError::Cache {
                cause: CacheError::Busy(_),
                ..
            })
        ));
        assert_eq!(busy.calls(), calls);
    }
}

#[test]
fn a_fetch_warning_survives_a_held_and_a_lost_entry() {
    for holding in [Holding::Succeeds, Holding::Missing, Holding::Busy] {
        let cache = Scripted::new(Seen::Absent, Installing::Publishes { warns: true }, holding);
        let readiness = cache.ready(true);
        let warning = readiness.warning.unwrap();
        assert_eq!(warning.release, release());
        assert_eq!(warning.error.to_string(), "parent sync");
        assert_eq!(readiness.entry.is_ok(), holding == Holding::Succeeds);
        assert_eq!(cache.calls(), ["inspect", "install", "hold"]);
    }
}

const USER_FILE: &str = "/xdg/config/winter/config.toml";
const DIRECTORY_FILE: &str = "/work/.winterrc";
const PIN_FILE: &str = "/work/.winter/config.toml";

type Log = Rc<RefCell<Vec<String>>>;

fn note(log: &Log, event: impl Into<String>) {
    log.borrow_mut().push(event.into());
}

fn selecting(role: &str, version: &str) -> String {
    format!("[versions]\n{role} = \"{version}\"\n")
}

#[derive(Clone, Copy, PartialEq)]
enum Store {
    Commits,
    Warns,
    Fails,
}

/// One recording double behind every port a default commit takes, all writing one event log.
struct World {
    log: Log,
    /// Files outside the lock. Its user file is never the one the commit may judge.
    files: MemoryFiles,
    /// What the locked reread returns; `Err` is an unsafe target.
    user: Result<Option<String>, ()>,
    lock_busy: bool,
    store: Store,
    /// Versions whose install fails, warns about its sync, or publishes an entry then lost.
    failing: &'static [&'static str],
    warning: &'static [&'static str],
    lost: &'static [&'static str],
    /// The role of the last commit, the only one a cache port may be asked for.
    role: Cell<Role>,
}

impl World {
    fn new(user: Option<String>) -> Self {
        Self {
            log: Log::default(),
            files: MemoryFiles::default().with(USER_FILE, selecting("hub", "9.9.9")),
            user: Ok(user),
            lock_busy: false,
            store: Store::Commits,
            failing: &[],
            warning: &[],
            lost: &[],
            role: Cell::new(Role::Hub),
        }
    }

    fn hub(version: &str) -> Self {
        Self::new(Some(selecting("hub", version)))
    }

    fn commit(&self, role: Role, expected: Option<&str>, change: Change) -> DefaultCommit {
        let env = DispatchEnv {
            cwd: "/work".into(),
            config_home: "/xdg/config".into(),
            cache_home: "/xdg/cache".into(),
            target: "target",
            inherited: Vec::new(),
        };
        self.role.set(role);
        let edit = Edit {
            role,
            expected: expected.map(version),
            change,
        };
        commit_default(&edit, &env, &self.files, self, self, self, Some(&Untouched))
    }

    /// Records a cache call, which has to name the edited role's release in the cache home.
    fn cached(&self, call: &str, home: &Path, release: &Release) {
        assert_eq!(home, Path::new("/xdg/cache"));
        assert_eq!((release.role, release.target), (self.role.get(), "target"));
        note(&self.log, format!("{call} {}", release.version.as_str()));
    }

    fn log(&self) -> Vec<String> {
        self.log.borrow().clone()
    }
}

/// The events of acquiring an uncached `version` and holding it.
fn acquired(version: &str) -> [String; 3] {
    ["inspect", "install", "hold"].map(|call| format!("{call} {version}"))
}

/// The events of `parts` in order, each written as a list separated by `, `.
fn events(parts: &[&str]) -> Vec<String> {
    parts
        .iter()
        .flat_map(|part| part.split(", "))
        .map(str::to_owned)
        .collect()
}

struct Logged {
    release: Release,
    log: Log,
}

impl Drop for Logged {
    fn drop(&mut self) {
        note(
            &self.log,
            format!("release {}", self.release.version.as_str()),
        );
    }
}

impl HeldEntry for Logged {
    fn release(&self) -> &Release {
        &self.release
    }
    fn executable(&self) -> &Path {
        Path::new("/entry/executable")
    }
    fn manifest(&self) -> &dyn ConfigFiles {
        &Files
    }
}

impl CacheView for World {
    fn versions(&self, _: &Path, _: Role, _: &'static str) -> Result<Vec<Version>, CacheError> {
        panic!("a commit enumerates nothing")
    }
    fn inspect(&self, home: &Path, release: &Release) -> Result<Entry, CacheError> {
        self.cached("inspect", home, release);
        Ok(Entry::Absent)
    }
    fn hold(&self, home: &Path, release: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        self.cached("hold", home, release);
        if self.lost.contains(&release.version.as_str()) {
            return Err(CacheError::Missing);
        }
        Ok(Box::new(Logged {
            release: release.clone(),
            log: self.log.clone(),
        }))
    }
}

impl VersionCache for World {
    fn install(
        &self,
        release: &Release,
        home: &Path,
        _: &dyn ReleaseSource,
    ) -> Result<InstallOutcome, InstallError> {
        let version = release.version.as_str();
        self.cached("install", home, release);
        if self.failing.contains(&version) {
            return Err(InstallError::ChecksumMismatch {
                release: release.clone(),
                url: "url".into(),
            });
        }
        Ok(InstallOutcome::Fetched {
            sync_warning: self
                .warning
                .contains(&version)
                .then(|| io::Error::other("parent sync")),
        })
    }
}

impl UserDefaults for World {
    fn lock(&self, config_home: &Path, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        assert_eq!(config_home, Path::new("/xdg/config"));
        note(&self.log, "lock");
        if self.lock_busy {
            return Err(DefaultError::Busy("/config".into()));
        }
        Ok(Box::new(Locked {
            log: self.log.clone(),
            user: self.user.clone(),
            store: self.store,
        }))
    }
}

struct Locked {
    log: Log,
    user: Result<Option<String>, ()>,
    store: Store,
}

impl Drop for Locked {
    fn drop(&mut self) {
        note(&self.log, "unlock");
    }
}

impl LockedDefaults for Locked {
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError> {
        note(&self.log, "read");
        match &self.user {
            Ok(content) => Ok(content.clone().map(String::into_bytes)),
            Err(()) => Err(DefaultError::UnsafePath("/config".into())),
        }
    }
    fn store(
        &mut self,
        role: Role,
        expected: Option<&Version>,
        next: Option<&Version>,
    ) -> Result<Publication, DefaultError> {
        let text = |version: Option<&Version>| version.map_or("none", Version::as_str).to_owned();
        note(
            &self.log,
            format!("store {role:?} {} {}", text(expected), text(next)),
        );
        match self.store {
            Store::Commits => Ok(Publication::Committed),
            Store::Warns => Ok(Publication::CommittedWithWarning(
                "/config".into(),
                io::Error::other("sync"),
            )),
            Store::Fails => Err(DefaultError::Io(
                "/config".into(),
                io::Error::other("disk full"),
            )),
        }
    }
}

fn committed(commit: DefaultCommit) -> Committed {
    commit.result.unwrap_or_else(|error| panic!("{error}"))
}

fn refused(commit: DefaultCommit) -> CommitError {
    match commit.result {
        Ok(_) => panic!("the commit is refused"),
        Err(error) => error,
    }
}

fn warned(commit: &DefaultCommit) -> Vec<&str> {
    commit
        .warnings
        .iter()
        .map(|warning| warning.release.version.as_str())
        .collect()
}

#[test]
fn a_commit_holds_the_candidate_before_it_locks_and_stores_the_expected_change() {
    let next = || version("2.0.0");
    for (user, expected, change, stored) in [
        (None, None, Change::First(next()), "store Hub none 2.0.0"),
        (None, None, Change::Set(next()), "store Hub none 2.0.0"),
        (
            Some("1.0.0"),
            Some("1.0.0"),
            Change::Set(next()),
            "store Hub 1.0.0 2.0.0",
        ),
        (
            Some("1.0.0"),
            Some("1.0.0"),
            Change::Upgrade(next()),
            "store Hub 1.0.0 2.0.0",
        ),
    ] {
        let world = World::new(user.map(|version| selecting("hub", version)));
        let done = committed(world.commit(Role::Hub, expected, change));
        assert!(matches!(
            done.saved,
            Saved::Published(Publication::Committed)
        ));
        assert!(done.overriding.is_none());
        let mut log = events(&["inspect 2.0.0, install 2.0.0, hold 2.0.0, lock, read"]);
        log.extend([stored.to_owned(), "unlock".to_owned()]);
        assert_eq!(world.log(), log);
        let entry = done.entry.unwrap();
        assert_eq!(entry.release().version, next());
        drop(entry);
        assert_eq!(world.log().last().unwrap(), "release 2.0.0");
    }
}

#[test]
fn clearing_reaches_no_cache_port() {
    let world = World::hub("1.0.0");
    let done = committed(world.commit(Role::Hub, Some("1.0.0"), Change::Clear));
    assert!(done.entry.is_none());
    assert_eq!(
        world.log(),
        events(&["lock, read, store Hub 1.0.0 none, unlock"])
    );
}

#[test]
fn another_roles_change_survives_and_a_local_choice_is_reported() {
    let both = format!("{}runner = \"7.0.0\"\n", selecting("hub", "1.0.0"));
    let world = World::new(Some(both));
    let done = committed(world.commit(Role::Hub, Some("1.0.0"), Change::Set(version("2.0.0"))));
    assert!(done.overriding.is_none());
    assert!(world.log().contains(&"store Hub 1.0.0 2.0.0".to_owned()));

    for (role, key, file) in [
        (Role::Hub, "hub", DIRECTORY_FILE),
        (Role::Workspace, "workspace", PIN_FILE),
    ] {
        for change in [Change::Set(version("2.0.0")), Change::Clear] {
            let mut world = World::new(Some(selecting(key, "1.0.0")));
            world.files = world.files.with(file, selecting(key, "5.0.0"));
            let done = committed(world.commit(role, Some("1.0.0"), change));
            let overriding = done.overriding.unwrap();
            assert_eq!(overriding.version, version("5.0.0"));
            let path = PathBuf::from(file);
            let source = if role == Role::Workspace {
                SelectionSource::Pin { file: path }
            } else {
                SelectionSource::Directory { file: path }
            };
            assert_eq!(overriding.source, source);
        }
    }
}

#[test]
fn an_unusable_locked_view_or_a_changed_baseline_is_never_stored() {
    fn unlocked() -> World {
        let mut world = World::hub("1.0.0");
        world.lock_busy = true;
        world
    }
    fn unreadable() -> World {
        let mut world = World::hub("1.0.0");
        world.user = Err(());
        world
    }
    fn malformed_default() -> World {
        World::hub("latest")
    }
    // The pin hides the default from the effective selection, which still resolves.
    fn malformed_default_behind_a_pin() -> World {
        let mut world = World::new(Some(selecting("workspace", "latest")));
        world.files = world.files.with(PIN_FILE, selecting("workspace", "5.0.0"));
        world
    }
    fn malformed_directory_choice() -> World {
        let mut world = World::hub("1.0.0");
        world.files = world.files.with(DIRECTORY_FILE, "not toml [");
        world
    }
    fn unchanged() -> World {
        World::hub("1.0.0")
    }
    fn removed() -> World {
        World::new(None)
    }
    type Is = fn(&DefaultError) -> bool;
    let invalid: Is = |error| matches!(error, DefaultError::Invalid(_));
    let stale: Is = |error| matches!(error, DefaultError::Stale);
    // The world, the edited role and baseline, the refusal, and the events under the lock.
    type Case = (fn() -> World, Role, Option<&'static str>, Is, &'static str);
    let cases: [Case; 8] = [
        (
            unlocked,
            Role::Hub,
            Some("1.0.0"),
            |error| matches!(error, DefaultError::Busy(_)),
            "lock",
        ),
        (
            unreadable,
            Role::Hub,
            Some("1.0.0"),
            |error| matches!(error, DefaultError::UnsafePath(_)),
            "lock, read, unlock",
        ),
        (
            malformed_default,
            Role::Hub,
            Some("1.0.0"),
            invalid,
            "lock, read, unlock",
        ),
        (
            malformed_default_behind_a_pin,
            Role::Workspace,
            None,
            invalid,
            "lock, read, unlock",
        ),
        (
            malformed_directory_choice,
            Role::Hub,
            Some("1.0.0"),
            invalid,
            "lock, read, unlock",
        ),
        (
            unchanged,
            Role::Hub,
            Some("0.9.0"),
            stale,
            "lock, read, unlock",
        ),
        (unchanged, Role::Hub, None, stale, "lock, read, unlock"),
        (
            removed,
            Role::Hub,
            Some("1.0.0"),
            stale,
            "lock, read, unlock",
        ),
    ];
    for (world, role, expected, is, locked) in cases {
        let mut changes = vec![
            Change::Set(version("2.0.0")),
            Change::Upgrade(version("2.0.0")),
            Change::Clear,
        ];
        // A first run has no baseline to find stale: a role selected since is a lost run.
        if !is(&DefaultError::Stale) {
            changes.push(Change::First(version("2.0.0")));
        }
        for change in changes {
            let world = world();
            let expected = expected.filter(|_| !matches!(change, Change::First(_)));
            let clear = change == Change::Clear;
            let error = refused(world.commit(role, expected, change));
            assert!(
                matches!(&error, CommitError::Default(cause) if is(cause)),
                "{error}"
            );
            let log = if clear {
                events(&[locked])
            } else {
                let mut log = acquired("2.0.0").to_vec();
                log.extend(events(&[locked, "release 2.0.0"]));
                log
            };
            assert_eq!(world.log(), log);
        }
    }
}

#[test]
fn a_lost_first_run_lets_both_guards_go_and_holds_the_winner() {
    for file in [None, Some(DIRECTORY_FILE)] {
        let mut world = World::new(file.is_none().then(|| selecting("hub", "3.0.0")));
        if let Some(file) = file {
            world.files = world.files.with(file, selecting("hub", "3.0.0"));
        }
        let done = committed(world.commit(Role::Hub, None, Change::First(version("2.0.0"))));
        let Saved::FirstLost(winner) = done.saved else {
            panic!("the competing selection wins");
        };
        assert_eq!(winner.version, version("3.0.0"));
        assert!(done.overriding.is_none());
        assert_eq!(done.entry.unwrap().release().version, version("3.0.0"));
        assert_eq!(
            world.log(),
            events(&[
                "inspect 2.0.0, install 2.0.0, hold 2.0.0, lock, read, unlock, release 2.0.0",
                "inspect 3.0.0, install 3.0.0, hold 3.0.0, release 3.0.0",
            ])
        );
    }
}

#[test]
fn a_failed_save_holds_nothing_and_calls_the_cache_no_further() {
    let mut world = World::new(None);
    world.store = Store::Fails;
    let error = refused(world.commit(Role::Hub, None, Change::First(version("2.0.0"))));
    assert!(matches!(error, CommitError::Default(DefaultError::Io(..))));
    assert_eq!(
        world.log(),
        events(&[
            "inspect 2.0.0, install 2.0.0, hold 2.0.0, lock, read, store Hub none 2.0.0",
            "unlock, release 2.0.0",
        ])
    );
}

#[test]
fn a_publication_warning_still_commits_and_a_failed_acquisition_never_locks() {
    let mut world = World::new(None);
    world.store = Store::Warns;
    let done = committed(world.commit(Role::Hub, None, Change::Set(version("2.0.0"))));
    assert!(matches!(
        done.saved,
        Saved::Published(Publication::CommittedWithWarning(..))
    ));
    assert!(done.entry.is_some());

    let mut world = World::new(None);
    world.failing = &["2.0.0"];
    let error = refused(world.commit(Role::Hub, None, Change::Set(version("2.0.0"))));
    assert!(matches!(error, CommitError::Ready(ReadyError::Install(_))));
    assert_eq!(world.log(), events(&["inspect 2.0.0, install 2.0.0"]));

    let mut world = World::new(None);
    world.files = world.files.with(DIRECTORY_FILE, selecting("hub", "3.0.0"));
    world.failing = &["3.0.0"];
    let error = refused(world.commit(Role::Hub, None, Change::First(version("2.0.0"))));
    let CommitError::Winner {
        winner,
        cause: ReadyError::Install(_),
    } = error
    else {
        panic!("{error}");
    };
    assert_eq!(winner.version, version("3.0.0"));
    let file = PathBuf::from(DIRECTORY_FILE);
    assert_eq!(winner.source, SelectionSource::Directory { file });
    assert_eq!(
        world.log(),
        events(&[
            "inspect 2.0.0, install 2.0.0, hold 2.0.0, lock, read, unlock, release 2.0.0",
            "inspect 3.0.0, install 3.0.0",
        ])
    );
}

#[test]
fn every_fetch_warning_survives_however_the_commit_ends() {
    let first = || Change::First(version("2.0.0"));
    for store in [Store::Warns, Store::Fails] {
        let mut world = World::new(None);
        world.store = store;
        world.warning = &["2.0.0"];
        let commit = world.commit(Role::Hub, None, first());
        assert_eq!(warned(&commit), ["2.0.0"]);
        assert_eq!(commit.result.is_ok(), store == Store::Warns);
    }
    // A lost first run, whose winner is then held, lost before its hold, or never fetched.
    for (lost, failing, warnings) in [
        (&[][..], &[][..], &["2.0.0", "3.0.0"][..]),
        (&["3.0.0"][..], &[][..], &["2.0.0", "3.0.0"][..]),
        (&[][..], &["3.0.0"][..], &["2.0.0"][..]),
    ] {
        let mut world = World::hub("3.0.0");
        world.warning = &["2.0.0", "3.0.0"];
        world.lost = lost;
        world.failing = failing;
        let commit = world.commit(Role::Hub, None, first());
        assert_eq!(warned(&commit), warnings);
        assert_eq!(commit.result.is_ok(), lost.is_empty() && failing.is_empty());
    }
}

/// How the cache differs from one that holds the selected release as it should.
#[derive(Clone, Copy, Debug)]
enum Flaw {
    None,
    Absent,
    Faulty(fn() -> EntryFault),
    Unreadable,
    LostHold(fn() -> CacheError),
    OtherRole,
    OtherVersion,
    OtherTarget,
    OtherExecutable,
    OtherManifest,
}

/// A cache view of [`release`] with one [`Flaw`], counting the guards it hands out and takes
/// back.
struct Holds {
    flaw: Flaw,
    taken: Cell<usize>,
    dropped: Rc<Cell<usize>>,
}

impl Holds {
    fn new(flaw: Flaw) -> Self {
        Self {
            flaw,
            taken: Cell::new(0),
            dropped: Rc::default(),
        }
    }

    /// Prepares a `hub` dispatch that selects [`release`] through `files`.
    fn prepare(&self, files: &MemoryFiles) -> Result<Prepared, DispatchError> {
        let env = DispatchEnv {
            cwd: "/work".into(),
            config_home: "/xdg".into(),
            cache_home: "/cache".into(),
            target: release().target,
            inherited: Vec::new(),
        };
        let request = DispatchRequest {
            role: Role::Hub,
            args: vec!["x".into()],
        };
        prepare_dispatch(request, &env, files, self)
    }
}

const HELD_DIR: &str = "/cache/winter/versions/hub/2.0.0/target";

fn selected_hub() -> MemoryFiles {
    MemoryFiles::default().with("/work/.winterrc", selecting("hub", "2.0.0"))
}

struct Entered {
    release: Release,
    executable: PathBuf,
    manifest: MemoryFiles,
    dropped: Rc<Cell<usize>>,
}

impl Drop for Entered {
    fn drop(&mut self) {
        self.dropped.set(self.dropped.get() + 1);
    }
}

impl HeldEntry for Entered {
    fn release(&self) -> &Release {
        &self.release
    }
    fn executable(&self) -> &Path {
        &self.executable
    }
    fn manifest(&self) -> &dyn ConfigFiles {
        &self.manifest
    }
}

impl CacheView for Holds {
    fn versions(&self, _: &Path, _: Role, _: &'static str) -> Result<Vec<Version>, CacheError> {
        panic!("dispatch enumerates nothing")
    }
    fn inspect(&self, _: &Path, _: &Release) -> Result<Entry, CacheError> {
        panic!("dispatch holds without inspecting")
    }
    fn hold(&self, _: &Path, wanted: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        match self.flaw {
            Flaw::Absent => return Err(CacheError::Missing),
            Flaw::Faulty(fault) => return Err(CacheError::Invalid(fault())),
            Flaw::Unreadable => {
                return Err(CacheError::Io(HELD_DIR.into(), io::Error::other("denied")));
            }
            _ => {}
        }
        let mut held = wanted.clone();
        let mut executable = Path::new(HELD_DIR).join("winter-hub");
        let mut role = "hub";
        match self.flaw {
            Flaw::LostHold(error) => return Err(error()),
            Flaw::OtherRole => held.role = Role::Runner,
            Flaw::OtherVersion => held.version = version("2.0.1"),
            Flaw::OtherTarget => held.target = "other",
            Flaw::OtherExecutable => executable = Path::new(HELD_DIR).join("other"),
            Flaw::OtherManifest => role = "runner",
            _ => {}
        }
        self.taken.set(self.taken.get() + 1);
        let manifest = format!(
            "role = \"{role}\"\nversion = \"2.0.0\"\ntarget = \"target\"\nhandoff = 1\n\
             executable = \"winter-hub\"\n"
        );
        Ok(Box::new(Entered {
            release: held,
            executable,
            manifest: MemoryFiles::default().with(&format!("{HELD_DIR}/component.toml"), manifest),
            dropped: self.dropped.clone(),
        }))
    }
}

#[test]
fn a_prepared_dispatch_reads_the_guarded_manifest_alone_and_holds_until_dropped() {
    let cache = Holds::new(Flaw::None);
    let files = selected_hub();
    let prepared = cache.prepare(&files).ok().unwrap();
    assert_eq!(
        prepared.request.executable,
        Path::new(HELD_DIR).join("winter-hub")
    );
    assert_eq!(prepared.request.args, ["x"]);
    assert_eq!(prepared.selection.version, version("2.0.0"));
    assert!(files.reads().iter().all(|path| !path.starts_with("/cache")));
    assert_eq!((cache.taken.get(), cache.dropped.get()), (1, 0));
    drop(prepared);
    assert_eq!(cache.dropped.get(), 1);
}

#[test]
fn a_dispatch_is_prepared_from_nothing_but_the_entry_it_selected() {
    type Expected = fn(&DispatchError) -> bool;
    let changed: Expected = |error| {
        matches!(
            error,
            DispatchError::Cache {
                cause: CacheError::Changed,
                ..
            }
        )
    };
    let unsafe_path: Expected = |error| {
        matches!(
            error,
            DispatchError::Cache {
                cause: CacheError::Invalid(EntryFault::UnsafePath(_)),
                ..
            }
        )
    };
    let cases: [(Flaw, Expected); 13] = [
        (Flaw::OtherRole, changed),
        (Flaw::OtherVersion, changed),
        (Flaw::OtherTarget, changed),
        (Flaw::OtherExecutable, changed),
        (Flaw::LostHold(|| CacheError::Changed), changed),
        (
            Flaw::LostHold(|| CacheError::Busy("/entry".into())),
            |error| {
                matches!(
                    error,
                    DispatchError::Cache {
                        cause: CacheError::Busy(_),
                        ..
                    }
                )
            },
        ),
        (Flaw::OtherManifest, |error| {
            matches!(error, DispatchError::InvalidManifest { .. })
        }),
        (
            Flaw::Absent,
            |error| matches!(error, DispatchError::NotCached { dir, .. } if dir == Path::new(HELD_DIR)),
        ),
        (
            Flaw::Faulty(|| EntryFault::Manifest("torn".into())),
            |error| {
                matches!(
                    error,
                    DispatchError::InvalidManifest { file, reason, .. }
                        if reason == "torn" && file == &Path::new(HELD_DIR).join("component.toml")
                )
            },
        ),
        (Flaw::Faulty(|| EntryFault::Handoff(2)), |error| {
            matches!(error, DispatchError::IncompatibleHandoff { handoff: 2, .. })
        }),
        (
            Flaw::Faulty(|| EntryFault::UnsafePath("/entry".into())),
            unsafe_path,
        ),
        (
            Flaw::Faulty(|| EntryFault::Executable("/entry".into())),
            |error| {
                matches!(
                    error,
                    DispatchError::Cache {
                        cause: CacheError::Invalid(EntryFault::Executable(_)),
                        ..
                    }
                )
            },
        ),
        (Flaw::Unreadable, |error| {
            matches!(
                error,
                DispatchError::Cache {
                    cause: CacheError::Io(..),
                    ..
                }
            )
        }),
    ];
    for (flaw, expected) in cases {
        let cache = Holds::new(flaw);
        let error = cache.prepare(&selected_hub()).err().unwrap();
        assert!(expected(&error), "{flaw:?}: {error:?}");
        assert_eq!(cache.taken.get(), cache.dropped.get(), "{flaw:?}");
    }
}

#[derive(Clone, Copy)]
enum Detach {
    Commit,
    Warn,
    Fail,
}

/// Script the selection changing when retirement begins and observe both lock boundaries.
struct RetirementWorld {
    files: MemoryFiles,
    user: Rc<RefCell<Option<String>>>,
    on_begin: Option<String>,
    pin: RefCell<Option<String>>,
    pin_on_begin: Option<String>,
    log: Log,
    locked: Rc<Cell<bool>>,
    published: Rc<Cell<bool>>,
    lock_fails: bool,
    read_fails: bool,
    detach: Detach,
    pending: bool,
    requested: &'static str,
    alias: Option<bool>,
}

impl RetirementWorld {
    fn new(stale: &str, fresh: &str) -> Self {
        Self {
            files: MemoryFiles::default().with(USER_FILE, selecting("workspace", stale)),
            user: Rc::new(RefCell::new(Some(selecting("workspace", stale)))),
            on_begin: Some(selecting("workspace", fresh)),
            pin: RefCell::new(None),
            pin_on_begin: None,
            log: Log::default(),
            locked: Rc::default(),
            published: Rc::new(Cell::new(true)),
            lock_fails: false,
            read_fails: false,
            detach: Detach::Commit,
            pending: false,
            requested: "2.0.0",
            alias: Some(false),
        }
    }

    fn remove(&self) -> UninstallReport {
        let env = DispatchEnv {
            cwd: "/work".into(),
            config_home: "/xdg/config".into(),
            cache_home: "/xdg/cache".into(),
            target: "target",
            inherited: Vec::new(),
        };
        uninstall(
            Role::Workspace,
            &version(self.requested),
            &env,
            self,
            self,
            self,
        )
    }
}

impl ConfigFiles for RetirementWorld {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if path == Path::new(PIN_FILE)
            && let Some(pin) = self.pin.borrow().as_ref()
        {
            note(&self.log, format!("pin {pin}"));
            return Ok(pin.as_bytes().to_vec());
        }
        self.files.read(path)
    }
}

struct RetirementDefaults {
    user: Rc<RefCell<Option<String>>>,
    log: Log,
    locked: Rc<Cell<bool>>,
    read_fails: bool,
}

impl Drop for RetirementDefaults {
    fn drop(&mut self) {
        assert!(self.locked.replace(false));
        note(&self.log, "unlock");
    }
}

impl UserDefaults for RetirementWorld {
    fn lock(&self, home: &Path, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        assert_eq!(home, Path::new("/xdg/config"));
        note(&self.log, "lock");
        if self.lock_fails {
            return Err(DefaultError::Busy("/config".into()));
        }
        assert!(!self.locked.replace(true));
        Ok(Box::new(RetirementDefaults {
            user: self.user.clone(),
            log: self.log.clone(),
            locked: self.locked.clone(),
            read_fails: self.read_fails,
        }))
    }
}

impl LockedDefaults for RetirementDefaults {
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError> {
        assert!(self.locked.get());
        note(&self.log, "read");
        if self.read_fails {
            return Err(DefaultError::UnsafePath("/config".into()));
        }
        Ok(self.user.borrow().clone().map(String::into_bytes))
    }
    fn store(
        &mut self,
        _: Role,
        _: Option<&Version>,
        _: Option<&Version>,
    ) -> Result<Publication, DefaultError> {
        panic!("removal never edits defaults")
    }
}

struct Retiring {
    log: Log,
    locked: Rc<Cell<bool>>,
    published: Rc<Cell<bool>>,
    detach: Detach,
    pending: bool,
    detached: bool,
    alias: Option<bool>,
}

impl Retirement for RetirementWorld {
    fn begin(&self, home: &Path, release: &Release) -> Result<Box<dyn Removal>, CacheError> {
        assert_eq!(home, Path::new("/xdg/cache"));
        assert_eq!(
            (release.role, &release.version, release.target),
            (Role::Workspace, &version(self.requested), "target")
        );
        note(&self.log, "begin");
        if let Some(content) = &self.on_begin {
            *self.user.borrow_mut() = Some(content.clone());
        }
        if let Some(pin) = &self.pin_on_begin {
            *self.pin.borrow_mut() = Some(pin.clone());
        }
        Ok(Box::new(Retiring {
            log: self.log.clone(),
            locked: self.locked.clone(),
            published: self.published.clone(),
            detach: self.detach,
            pending: self.pending,
            detached: false,
            alias: self.alias,
        }))
    }
}

impl Drop for Retiring {
    fn drop(&mut self) {
        note(&self.log, "end");
    }
}

impl Removal for Retiring {
    fn same_version_dir(&self, _: &Version) -> Result<bool, CacheError> {
        assert!(self.locked.get());
        note(&self.log, "alias");
        self.alias
            .ok_or_else(|| CacheError::Io("/version".into(), io::Error::other("lookup")))
    }
    fn detach(&mut self) -> Result<Publication, CacheError> {
        assert!(self.locked.get(), "detach must hold the defaults guard");
        note(&self.log, "detach");
        if matches!(self.detach, Detach::Fail) {
            return Err(CacheError::Io("/entry".into(), io::Error::other("rename")));
        }
        if !self.published.replace(false) {
            return Ok(Publication::Unchanged);
        }
        self.detached = true;
        Ok(if matches!(self.detach, Detach::Warn) {
            Publication::CommittedWithWarning("/entry".into(), io::Error::other("sync"))
        } else {
            Publication::Committed
        })
    }
    fn finish(self: Box<Self>) -> Result<Removed, CacheError> {
        assert!(
            !self.locked.get(),
            "cleanup must not hold the defaults guard"
        );
        note(&self.log, "finish");
        Ok(if self.pending {
            Removed::CleanupPending("/staging-remove".into(), io::Error::other("cleanup"))
        } else if self.detached {
            Removed::Detached
        } else {
            Removed::Absent
        })
    }
}

#[test]
fn retirement_case_alias_identity_controls_protection_and_fails_closed() {
    for (alias, protected, failed) in [
        (Some(true), true, false),
        (Some(false), false, false),
        (None, false, true),
    ] {
        let mut world = RetirementWorld::new("1.0.0", "2.0.0-rc.1");
        world.requested = "2.0.0-RC.1";
        world.alias = alias;
        let report = world.remove();
        if protected {
            assert!(matches!(
                report.result,
                Err(UninstallError::Protected { .. })
            ));
        } else if failed {
            assert!(matches!(report.result, Err(UninstallError::Cache(_))));
        } else {
            assert!(matches!(report.result, Ok(Removed::Detached)));
        }
        assert_eq!(world.published.get(), protected || failed);
    }
}

#[test]
fn retirement_checks_the_fresh_locked_selection_not_the_stale_snapshot() {
    // A stale read would permit this removal; the selection changes at begin.
    let world = RetirementWorld::new("1.0.0", "2.0.0");
    let report = world.remove();
    assert!(matches!(
        report.result,
        Err(UninstallError::Protected {
            effective: Some(_),
            default: Some(_)
        })
    ));
    assert!(world.published.get());
    assert_eq!(
        *world.log.borrow(),
        events(&["begin, lock, read, unlock, end"])
    );

    // Conversely, a stale selected default must not prevent an unprotected removal.
    let world = RetirementWorld::new("2.0.0", "1.0.0");
    assert!(matches!(world.remove().result, Ok(Removed::Detached)));
    assert!(!world.published.get());
    assert_eq!(
        *world.log.borrow(),
        events(&["begin, lock, read, detach, unlock, finish, end"])
    );
}

#[test]
fn retirement_checks_the_pin_changed_before_the_locked_selection_read() {
    let mut world = RetirementWorld::new("1.0.0", "1.0.0");
    *world.pin.borrow_mut() = Some(selecting("workspace", "1.0.0"));
    world.pin_on_begin = Some(selecting("workspace", "2.0.0"));
    let report = world.remove();
    assert!(matches!(
        report.result,
        Err(UninstallError::Protected {
            effective: Some(_),
            default: None
        })
    ));
    assert!(world.published.get());
    assert_eq!(
        *world.log.borrow(),
        events(&[
            "begin, lock, read",
            &format!("pin {}", selecting("workspace", "2.0.0")),
            "unlock, end",
        ])
    );
}

#[test]
fn retirement_checks_both_selection_results_and_refuses_errors() {
    let mut effective = RetirementWorld::new("1.0.0", "1.0.0");
    effective.files = effective
        .files
        .with(PIN_FILE, selecting("workspace", "2.0.0"));
    effective.published.set(false);
    assert!(matches!(
        effective.remove().result,
        Err(UninstallError::Protected {
            effective: Some(_),
            default: None
        })
    ));

    let mut masked = RetirementWorld::new("1.0.0", "2.0.0");
    masked.files = masked.files.with(PIN_FILE, selecting("workspace", "3.0.0"));
    assert!(matches!(
        masked.remove().result,
        Err(UninstallError::Protected {
            effective: None,
            default: Some(_)
        })
    ));
    assert!(masked.published.get());

    let mut invalid = RetirementWorld::new("1.0.0", "latest");
    invalid.files = invalid
        .files
        .with(PIN_FILE, selecting("workspace", "3.0.0"));
    assert!(matches!(
        invalid.remove().result,
        Err(UninstallError::Default(DefaultError::Invalid(_)))
    ));
    assert!(invalid.published.get());

    let mut invalid_effective = RetirementWorld::new("1.0.0", "1.0.0");
    invalid_effective.files = invalid_effective.files.with(PIN_FILE, "not toml [");
    assert!(matches!(
        invalid_effective.remove().result,
        Err(UninstallError::Default(DefaultError::Invalid(_)))
    ));
    assert!(invalid_effective.published.get());

    for failure in 0..3 {
        let mut world = RetirementWorld::new("1.0.0", "1.0.0");
        world.lock_fails = failure == 0;
        world.read_fails = failure == 1;
        if failure == 2 {
            world.detach = Detach::Fail;
        }
        assert!(world.remove().result.is_err());
        assert!(world.published.get());
        assert!(!world.log.borrow().iter().any(|event| event == "finish"));
    }
}

#[test]
fn retirement_reports_committed_sync_and_cleanup_failures_without_restoring() {
    for pending in [false, true] {
        let mut world = RetirementWorld::new("1.0.0", "1.0.0");
        world.detach = Detach::Warn;
        world.pending = pending;
        let report = world.remove();
        let reply = uninstall_reply(&report, Duration::from_secs(1));
        let stderr = String::from_utf8(reply.stderr).unwrap();
        assert!(stderr.contains("durability is uncertain"));
        if pending {
            assert_eq!(reply.exit_code, 1);
            assert!(reply.stdout.is_empty());
            assert!(stderr.contains("removed; cleanup pending at /staging-remove"));
        } else {
            assert_eq!(reply.exit_code, 0);
        }
        let (path, warning) = report.warning.unwrap();
        assert_eq!(path, Path::new("/entry"));
        assert_eq!(warning.to_string(), "sync");
        if pending {
            assert!(
                matches!(report.result, Ok(Removed::CleanupPending(path, _)) if path == Path::new("/staging-remove"))
            );
        } else {
            assert!(matches!(report.result, Ok(Removed::Detached)));
        }
        assert!(!world.published.get());
        assert_eq!(
            *world.log.borrow(),
            events(&["begin, lock, read, detach, unlock, finish, end"])
        );
    }
}
