use std::cell::Cell;
use std::io;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use winter_platform::{
    CacheError, CacheView, ConfigFiles, DefaultError, Entry, HeldEntry, LockedDefaults,
    Publication, Release, Removal, Removed, Retirement, Role, UserDefaults, Version,
};

struct Files;
impl ConfigFiles for Files {
    fn read(&self, _: &Path) -> io::Result<Vec<u8>> {
        Ok(Vec::new())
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
struct RemovalGuard(Rc<Cell<usize>>);
impl Drop for RemovalGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
impl Removal for RemovalGuard {
    fn detach(&mut self) -> Result<Publication, CacheError> {
        Ok(Publication::Committed)
    }
    fn finish(self: Box<Self>) -> Result<Removed, CacheError> {
        Ok(Removed::Detached)
    }
}
impl Retirement for View {
    fn begin(&self, _: &Path, _: &Release) -> Result<Box<dyn Removal>, CacheError> {
        Ok(Box::new(RemovalGuard(self.0.clone())))
    }
}
struct Defaults(Rc<Cell<usize>>);
struct DefaultGuard(Rc<Cell<usize>>);
impl Drop for DefaultGuard {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}
impl UserDefaults for Defaults {
    fn lock(&self, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        Ok(Box::new(DefaultGuard(self.0.clone())))
    }
}
impl LockedDefaults for DefaultGuard {
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError> {
        Ok(None)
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
    assert!(held.manifest().read(Path::new("/")).is_ok());
    drop(held);
    let mut removal = view.begin(Path::new("/"), &release).unwrap();
    assert!(matches!(removal.detach(), Ok(Publication::Committed)));
    assert!(matches!(removal.finish(), Ok(Removed::Detached)));
    let mut locked = Defaults(drops.clone()).lock(Path::new("/")).unwrap();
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
