use std::cell::{Cell, RefCell};
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use winter_platform::{
    CacheError, CacheView, CatalogError, CatalogFault, ConfigFiles, DefaultError, DiscoveryError,
    Entry, EntryFault, HeldEntry, InstallError, InstallOutcome, LockedDefaults, Publication,
    Published, Readiness, ReadyError, Release, ReleaseCatalog, ReleaseSource, Removal, Removed,
    Retirement, Role, SourceError, UserDefaults, Version, VersionCache, Wanted, ensure_ready,
    resolve_wanted,
};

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
    fn lock(&self, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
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
        .lock(Path::new("/"))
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
