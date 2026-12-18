//! Exclusive entry retirement and descriptor-relative reclamation.
use super::*;
use crate::versions::{Publication, Removal, Removed, Retirement};
use std::sync::atomic::{AtomicU64, Ordering};

static NONCE: AtomicU64 = AtomicU64::new(0);

/// How often a creating open that found nothing is repeated.
const CREATE_RETRIES: u32 = 100;

#[cfg(test)]
mod faults;

impl Retirement for HostVersionCache<'_> {
    fn begin(&self, home: &Path, release: &Release) -> Result<Box<dyn Removal>, CacheError> {
        let (dir, path) = create_parent(home, release)?;
        let lock_path = path.join(format!("{}.lock", release.target));
        let lock_name = c_name(lock_path.file_name().unwrap())
            .map_err(|e| CacheError::Io(lock_path.clone(), e))?;
        // SAFETY: valid directory and name, no symlink traversal, descriptor owns lock.
        let fd = unsafe {
            libc::openat(
                dir.as_raw_fd(),
                lock_name.as_ptr(),
                libc::O_RDWR
                    | libc::O_CREAT
                    | libc::O_NOFOLLOW
                    | libc::O_CLOEXEC
                    | libc::O_NONBLOCK,
                0o644,
            )
        };
        if fd < 0 {
            return Err(CacheError::Io(lock_path, io::Error::last_os_error()));
        }
        // SAFETY: newly opened descriptor.
        let lock = unsafe { OwnedFd::from_raw_fd(fd) };
        let stat = fstat(lock.as_raw_fd()).map_err(|e| CacheError::Io(lock_path.clone(), e))?;
        if !is(stat.st_mode, libc::S_IFREG) || stat.st_nlink != 1 {
            return Err(CacheError::Invalid(EntryFault::UnsafePath(lock_path)));
        }
        lock_exclusive(&lock, &lock_path, &self.limits)?;
        check_scope(home, release, &dir, &lock)?;
        recover(&dir, &path, release.target, &|| {
            check_scope(home, release, &dir, &lock)
                .map_err(|error| io::Error::other(error.to_string()))
        })?;
        let target = path.join(release.target);
        let entry = match step(dir.as_raw_fd(), OsStr::new(release.target))
            .map_err(|e| CacheError::Io(target.clone(), e))?
        {
            Step::Absent => None,
            Step::Unsafe(_) => return Err(CacheError::Invalid(EntryFault::UnsafePath(target))),
            Step::Open(entry) => {
                lock_exclusive(&entry, &target, &self.limits)?;
                check_identity(&dir, &entry, OsStr::new(release.target))?;
                Some(entry)
            }
        };
        check_scope(home, release, &dir, &lock)?;
        Ok(Box::new(Guard {
            dir,
            lock,
            entry,
            root: path,
            target: release.target,
            home: home.to_owned(),
            release: release.clone(),
            detached: None,
        }))
    }
}

pub(super) fn create_parent(
    home: &Path,
    release: &Release,
) -> Result<(OwnedFd, PathBuf), CacheError> {
    walk_parent(home, release, true)
}

fn walk_parent(
    home: &Path,
    release: &Release,
    create: bool,
) -> Result<(OwnedFd, PathBuf), CacheError> {
    validate_target(home, release.target)?;
    let names = entry_names(release);
    if create {
        std::fs::create_dir_all(home).map_err(|e| CacheError::Io(home.to_owned(), e))?;
    }
    let mut dir: OwnedFd = File::open(home)
        .map_err(|e| CacheError::Io(home.to_owned(), e))?
        .into();
    let mut path = home.to_owned();
    for name in names[..4].iter().map(OsStr::new) {
        path.push(name);
        dir = descend(&dir, name, &path, create)?;
    }
    Ok((dir, path))
}

/// Opens the directory `name` of `dir` without following a link, first making it if `create` is
/// set and it is absent. `path` is where it lies.
fn descend(dir: &OwnedFd, name: &OsStr, path: &Path, create: bool) -> Result<OwnedFd, CacheError> {
    let io = |error| CacheError::Io(path.to_owned(), error);
    let mut next = step(dir.as_raw_fd(), name).map_err(io)?;
    if create && matches!(next, Step::Absent) {
        let c = c_name(name).map_err(io)?;
        // SAFETY: dir and name are valid.
        if unsafe { libc::mkdirat(dir.as_raw_fd(), c.as_ptr(), 0o755) } != 0 {
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::AlreadyExists {
                return Err(io(e));
            }
        }
        next = step(dir.as_raw_fd(), name).map_err(io)?;
    }
    match next {
        Step::Open(next) => Ok(next),
        _ => Err(CacheError::Invalid(EntryFault::UnsafePath(path.to_owned()))),
    }
}

/// Opens the lock file of `release`, making it and the directories above it as needed. No link
/// below `home` is followed; `home` itself may be one.
pub(in crate::install::cache) fn installer_lock(
    home: &Path,
    release: &Release,
) -> Result<File, CacheError> {
    validate_target(home, release.target)?;
    std::fs::create_dir_all(home).map_err(|e| CacheError::Io(home.to_owned(), e))?;
    let mut dir: OwnedFd = File::open(home)
        .map_err(|e| CacheError::Io(home.to_owned(), e))?
        .into();
    let mut path = home.to_owned();
    for name in &entry_names(release)[..4] {
        path.push(name);
        dir = descend(&dir, OsStr::new(name), &path, true)?;
    }
    let name = format!("{}.lock", release.target);
    path.push(&name);
    let io = |e| CacheError::Io(path.clone(), e);
    let c = c_name(OsStr::new(&name)).map_err(io)?;
    let flags =
        libc::O_WRONLY | libc::O_CREAT | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    // macOS can answer ENOENT to a creating open that races another of the same file.
    let mut missed = 0;
    loop {
        // SAFETY: name is a valid C string and dir is an open directory.
        let fd = unsafe { libc::openat(dir.as_raw_fd(), c.as_ptr(), flags, 0o644 as libc::c_uint) };
        if fd >= 0 {
            // SAFETY: fd was just opened and is owned by nothing else.
            return Ok(unsafe { File::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::Interrupted => {}
            io::ErrorKind::NotFound if missed < CREATE_RETRIES => missed += 1,
            _ => return Err(io(error)),
        }
    }
}

pub(in crate::install::cache) fn installer_sweep(
    home: &Path,
    release: &Release,
    file: &File,
) -> Result<(), CacheError> {
    let (dir, root) = walk_parent(home, release, false)?;
    let lock: OwnedFd = file
        .try_clone()
        .map_err(|e| CacheError::Io(root.clone(), e))?
        .into();
    check_scope(home, release, &dir, &lock)?;
    let check =
        || check_scope(home, release, &dir, &lock).map_err(|e| io::Error::other(e.to_string()));
    recover(&dir, &root, release.target, &check)?;
    let prefix = format!(".staging-{}-", release.target);
    for name in list(&dir, &root)? {
        if name
            .as_bytes()
            .strip_prefix(prefix.as_bytes())
            .is_some_and(|s| !s.is_empty() && s.iter().all(u8::is_ascii_digit))
        {
            let path = root.join(&name);
            remove_tree(&dir, &name, &path, &check).map_err(|e| CacheError::Io(path, e))?;
        }
    }
    Ok(())
}

fn lock_exclusive(fd: &OwnedFd, path: &Path, limits: &Limits) -> Result<(), CacheError> {
    let started = Instant::now();
    loop {
        // SAFETY: descriptor is open.
        if unsafe { libc::flock(fd.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let e = io::Error::last_os_error();
        if e.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if e.kind() != io::ErrorKind::WouldBlock {
            return Err(CacheError::Io(path.to_owned(), e));
        }
        if started.elapsed() >= limits.lock_wait {
            return Err(CacheError::Busy(path.to_owned()));
        }
        thread::sleep(limits.lock_poll);
    }
}

fn check_identity(parent: &OwnedFd, entry: &OwnedFd, name: &OsStr) -> Result<(), CacheError> {
    let held = fstat(entry.as_raw_fd()).map_err(|e| CacheError::Io(PathBuf::from(name), e))?;
    let now = lstat_at(parent.as_raw_fd(), name).map_err(|_| CacheError::Changed)?;
    if !is(now.st_mode, libc::S_IFDIR) || (now.st_dev, now.st_ino) != (held.st_dev, held.st_ino) {
        return Err(CacheError::Changed);
    }
    Ok(())
}

fn check_scope(
    home: &Path,
    release: &Release,
    dir: &OwnedFd,
    lock: &OwnedFd,
) -> Result<(), CacheError> {
    let (current, _) = walk_parent(home, release, false).map_err(|_| CacheError::Changed)?;
    let held = fstat(dir.as_raw_fd()).map_err(|e| CacheError::Io(home.to_owned(), e))?;
    let now = fstat(current.as_raw_fd()).map_err(|e| CacheError::Io(home.to_owned(), e))?;
    if (held.st_dev, held.st_ino) != (now.st_dev, now.st_ino) {
        return Err(CacheError::Changed);
    }
    let held = fstat(lock.as_raw_fd()).map_err(|e| CacheError::Io(home.to_owned(), e))?;
    let name = format!("{}.lock", release.target);
    let now = lstat_at(dir.as_raw_fd(), OsStr::new(&name)).map_err(|_| CacheError::Changed)?;
    if !is(now.st_mode, libc::S_IFREG)
        || now.st_nlink != 1
        || (held.st_dev, held.st_ino) != (now.st_dev, now.st_ino)
    {
        return Err(CacheError::Changed);
    }
    Ok(())
}

struct Guard {
    dir: OwnedFd,
    lock: OwnedFd,
    entry: Option<OwnedFd>,
    root: PathBuf,
    target: &'static str,
    home: PathBuf,
    release: Release,
    detached: Option<OsString>,
}
impl Removal for Guard {
    fn same_version_dir(&self, version: &Version) -> Result<bool, CacheError> {
        check_scope(&self.home, &self.release, &self.dir, &self.lock)?;
        let other = Release {
            version: version.clone(),
            ..self.release.clone()
        };
        let names = entry_names(&other);
        let same = match locate(&self.home, &names[..4])? {
            Located::Absent => false,
            Located::Unsafe(path) => return Err(CacheError::Invalid(EntryFault::UnsafePath(path))),
            Located::Dir(dir) => {
                let held = fstat(self.dir.as_raw_fd())
                    .map_err(|e| CacheError::Io(self.root.clone(), e))?;
                let seen =
                    fstat(dir.as_raw_fd()).map_err(|e| CacheError::Io(self.root.clone(), e))?;
                (held.st_dev, held.st_ino) == (seen.st_dev, seen.st_ino)
            }
        };
        check_scope(&self.home, &self.release, &self.dir, &self.lock)?;
        Ok(same)
    }

    fn detach(&mut self) -> Result<Publication, CacheError> {
        let Some(entry) = &self.entry else {
            return Ok(Publication::Unchanged);
        };
        if self.detached.is_some() {
            return Ok(Publication::Unchanged);
        }
        check_identity(&self.dir, entry, OsStr::new(self.target))?;
        let name = loop {
            let name = OsString::from(format!(
                ".staging-{}-remove-{}-{}",
                self.target,
                std::process::id(),
                NONCE.fetch_add(1, Ordering::Relaxed)
            ));
            match lstat_at(self.dir.as_raw_fd(), &name) {
                Err(e) if e.kind() == io::ErrorKind::NotFound => break name,
                Err(e) => return Err(CacheError::Io(self.root.join(&name), e)),
                Ok(_) => {}
            }
        };
        let from = c_name(OsStr::new(self.target)).unwrap();
        let to = c_name(&name).unwrap();
        check_scope(&self.home, &self.release, &self.dir, &self.lock)?;
        check_identity(&self.dir, entry, OsStr::new(self.target))?;
        let rename = || {
            // SAFETY: names and parent descriptor are valid and refer to siblings.
            if unsafe {
                libc::renameat(
                    self.dir.as_raw_fd(),
                    from.as_ptr(),
                    self.dir.as_raw_fd(),
                    to.as_ptr(),
                )
            } != 0
            {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        };
        #[cfg(test)]
        let result = faults::at(faults::Point::BeforeRename).and_then(|()| rename());
        #[cfg(not(test))]
        let result = rename();
        result.map_err(|error| CacheError::Io(self.root.join(self.target), error))?;
        self.detached = Some(name);
        let sync = || {
            // SAFETY: directory descriptor is open.
            if unsafe { libc::fsync(self.dir.as_raw_fd()) } != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        };
        #[cfg(test)]
        let result = faults::at(faults::Point::AfterRename).and_then(|()| sync());
        #[cfg(not(test))]
        let result = sync();
        if let Err(error) = result {
            return Ok(Publication::CommittedWithWarning(self.root.clone(), error));
        }
        Ok(Publication::Committed)
    }
    fn finish(self: Box<Self>) -> Result<Removed, CacheError> {
        let Some(name) = &self.detached else {
            return Ok(Removed::Absent);
        };
        if let Err(error) = check_scope(&self.home, &self.release, &self.dir, &self.lock) {
            return Ok(Removed::CleanupPending(
                self.root.join(name),
                io::Error::other(error.to_string()),
            ));
        }
        if let Some(entry) = &self.entry
            && let Err(error) = check_identity(&self.dir, entry, name)
        {
            return Ok(Removed::CleanupPending(
                self.root.join(name),
                io::Error::other(error.to_string()),
            ));
        }
        let cleanup = || {
            remove_tree(&self.dir, name, &self.root.join(name), &|| {
                check_scope(&self.home, &self.release, &self.dir, &self.lock)
                    .map_err(|error| io::Error::other(error.to_string()))
            })
        };
        #[cfg(test)]
        let result = faults::at(faults::Point::Cleanup).and_then(|()| cleanup());
        #[cfg(not(test))]
        let result = cleanup();
        match result {
            Ok(()) => Ok(Removed::Detached),
            Err(e) => Ok(Removed::CleanupPending(self.root.join(name), e)),
        }
    }
}

fn remove_tree(
    parent: &OwnedFd,
    name: &OsStr,
    path: &Path,
    check: &dyn Fn() -> io::Result<()>,
) -> io::Result<()> {
    check()?;
    match step(parent.as_raw_fd(), name)? {
        Step::Absent => return Ok(()),
        Step::Open(dir) => {
            let check_child = || {
                check()?;
                check_identity(parent, &dir, name)
                    .map_err(|error| io::Error::other(error.to_string()))
            };
            check_child()?;
            let names = list(&dir, path).map_err(|e| io::Error::other(e.to_string()))?;
            for child in names {
                remove_tree(&dir, &child, &path.join(&child), &check_child)?;
            }
            let c = c_name(name)?;
            check_child()?;
            // SAFETY: valid parent and name; removes only an empty directory.
            if unsafe { libc::unlinkat(parent.as_raw_fd(), c.as_ptr(), libc::AT_REMOVEDIR) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
        Step::Unsafe(_) => {
            let c = c_name(name)?;
            check()?;
            // SAFETY: valid parent and name; does not follow symlinks.
            if unsafe { libc::unlinkat(parent.as_raw_fd(), c.as_ptr(), 0) } != 0 {
                return Err(io::Error::last_os_error());
            }
        }
    }
    Ok(())
}

fn recover(
    dir: &OwnedFd,
    root: &Path,
    target: &str,
    check: &dyn Fn() -> io::Result<()>,
) -> Result<(), CacheError> {
    let prefix = format!(".staging-{target}-remove-");
    for name in list(dir, root)? {
        if name
            .as_bytes()
            .strip_prefix(prefix.as_bytes())
            .is_some_and(|suffix| {
                let Some(index) = suffix.iter().position(|byte| *byte == b'-') else {
                    return false;
                };
                let (pid, nonce) = (&suffix[..index], &suffix[index + 1..]);
                !pid.is_empty()
                    && !nonce.is_empty()
                    && pid.iter().all(u8::is_ascii_digit)
                    && nonce.iter().all(u8::is_ascii_digit)
            })
        {
            let path = root.join(&name);
            remove_tree(dir, &name, &path, check).map_err(|e| CacheError::Io(path, e))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_gate::leasing;
    use crate::{HostFiles, Version};
    use std::fs;
    use std::os::unix::fs::symlink;

    fn release() -> Release {
        Release {
            role: Role::Hub,
            version: Version::parse("1.2.3").unwrap(),
            target: "test-target",
        }
    }

    #[test]
    fn version_directory_alias_check_is_read_only_and_confined() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let home = home.path().canonicalize().unwrap();
        let requested = Release {
            version: Version::parse("1.2.3-RC.1").unwrap(),
            ..release()
        };
        let alternate = Version::parse("1.2.3-rc.1").unwrap();
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let guard = cache.begin(&home, &requested).unwrap();
        let other = home.join("winter/versions/hub/1.2.3-rc.1");
        let insensitive = other.exists();
        assert_eq!(guard.same_version_dir(&alternate).unwrap(), insensitive);
        assert!(
            !home
                .join("winter/versions/hub/1.2.3-RC.1/test-target")
                .exists()
        );
        if !insensitive {
            fs::create_dir(&other).unwrap();
            assert!(!guard.same_version_dir(&alternate).unwrap());
            fs::remove_dir(&other).unwrap();
            symlink(home.join("winter/versions/hub/1.2.3-RC.1"), &other).unwrap();
            assert!(matches!(
                guard.same_version_dir(&alternate),
                Err(CacheError::Invalid(EntryFault::UnsafePath(_)))
            ));
        }
    }

    #[test]
    fn path_targets_are_rejected_without_creating_cache() {
        let _gate = leasing();
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().canonicalize().unwrap().join("new");
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        for target in ["", ".", "..", "../escape", "a/b", "/absolute", "x\0y"] {
            let release = Release {
                target,
                ..release()
            };
            assert!(matches!(
                cache.begin(&home, &release),
                Err(CacheError::Invalid(EntryFault::UnsafePath(_)))
            ));
            assert!(!home.exists());
        }
    }

    #[test]
    fn corrupt_entry_detaches_and_internal_links_do_not_escape() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let home_dir = home.path().canonicalize().unwrap();
        let root = home_dir.as_path().join("winter/versions/hub/1.2.3");
        let entry = root.join("test-target");
        fs::create_dir_all(&entry).unwrap();
        let outside = home_dir.as_path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("keep"), "keep").unwrap();
        symlink(&outside, entry.join("link")).unwrap();
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let mut guard = cache.begin(home_dir.as_path(), &release()).unwrap();
        assert!(matches!(guard.detach().unwrap(), Publication::Committed));
        assert!(!entry.exists());
        assert!(matches!(guard.finish().unwrap(), Removed::Detached));
        assert!(outside.join("keep").exists());
        assert!(root.join("test-target.lock").exists());
    }

    #[test]
    fn dropping_guard_preserves_corrupt_entry() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let home_dir = home.path().canonicalize().unwrap();
        let entry = home_dir
            .as_path()
            .join("winter/versions/hub/1.2.3/test-target");
        fs::create_dir_all(&entry).unwrap();
        fs::write(entry.join("data"), "untouched").unwrap();
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        drop(cache.begin(home_dir.as_path(), &release()).unwrap());
        assert_eq!(fs::read(entry.join("data")).unwrap(), b"untouched");
    }

    #[test]
    fn missing_cache_home_creates_only_parents_and_lock() {
        let _gate = leasing();
        let root = tempfile::tempdir().unwrap();
        let root_dir = root.path().canonicalize().unwrap();
        let home = root_dir.as_path().join("new/cache");
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let mut guard = cache.begin(&home, &release()).unwrap();
        assert!(matches!(guard.detach().unwrap(), Publication::Unchanged));
        assert!(matches!(guard.finish().unwrap(), Removed::Absent));
        let version = home.join("winter/versions/hub/1.2.3");
        assert!(version.join("test-target.lock").is_file());
        assert!(!version.join("test-target").exists());
    }

    #[test]
    fn linked_home_and_ancestor_allow_retirement_and_detect_retargeting() {
        let _gate = leasing();
        let root = tempfile::tempdir().unwrap();
        let root_dir = root.path().canonicalize().unwrap();
        for linked_home in [false, true] {
            let real = root_dir.join(format!("real-{linked_home}"));
            fs::create_dir(&real).unwrap();
            let link = root_dir.join(format!("link-{linked_home}"));
            symlink(&real, &link).unwrap();
            let home = if linked_home {
                link.clone()
            } else {
                link.join("cache")
            };
            let entry = home.join("winter/versions/hub/1.2.3/test-target");
            fs::create_dir_all(&entry).unwrap();
            fs::write(entry.join("data"), "keep").unwrap();
            let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
            let mut guard = cache.begin(&home, &release()).unwrap();
            let replacement = root_dir.join(format!("replacement-{linked_home}"));
            fs::create_dir(&replacement).unwrap();
            fs::remove_file(&link).unwrap();
            symlink(&replacement, &link).unwrap();
            assert!(matches!(guard.detach(), Err(CacheError::Changed)));
            assert_eq!(
                fs::read(real.join(if linked_home {
                    "winter/versions/hub/1.2.3/test-target/data"
                } else {
                    "cache/winter/versions/hub/1.2.3/test-target/data"
                }))
                .unwrap(),
                b"keep"
            );
        }
    }

    #[test]
    fn moved_open_directory_is_not_emptied() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let home_dir = home.path().canonicalize().unwrap();
        let original = home_dir.as_path().join("tree");
        let moved = home_dir.as_path().join("moved");
        fs::create_dir(&original).unwrap();
        fs::write(original.join("keep"), b"safe").unwrap();
        let dir = match locate(home_dir.as_path(), &[]).unwrap() {
            Located::Dir(dir) => dir,
            _ => panic!("missing fixture"),
        };
        let calls = std::cell::Cell::new(0);
        let check = || {
            let n = calls.get() + 1;
            calls.set(n);
            if n == 3 {
                fs::rename(&original, &moved)?;
                fs::create_dir(&original)?;
            }
            Ok(())
        };
        assert!(remove_tree(&dir, OsStr::new("tree"), &original, &check).is_err());
        assert_eq!(fs::read(moved.join("keep")).unwrap(), b"safe");
    }

    #[test]
    fn replacement_of_lock_or_parent_refuses_detach() {
        let _gate = leasing();
        for replace_parent in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let home_dir = home.path().canonicalize().unwrap();
            let root = home_dir.as_path().join("winter/versions/hub/1.2.3");
            let entry = root.join("test-target");
            fs::create_dir_all(&entry).unwrap();
            fs::write(entry.join("data"), "untouched").unwrap();
            let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
            let mut guard = cache.begin(home_dir.as_path(), &release()).unwrap();
            let moved = root.with_file_name("old-version");
            if replace_parent {
                fs::rename(&root, &moved).unwrap();
                fs::create_dir(&root).unwrap();
            } else {
                fs::rename(root.join("test-target.lock"), root.join("old-lock")).unwrap();
                fs::write(root.join("test-target.lock"), "").unwrap();
            }
            assert!(matches!(guard.detach(), Err(CacheError::Changed)));
            let original = if replace_parent {
                moved.join("test-target")
            } else {
                entry
            };
            assert_eq!(fs::read(original.join("data")).unwrap(), b"untouched");
        }
    }

    #[test]
    fn lock_replaced_while_waiting_for_entry_refuses_begin() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let home_dir = home.path().canonicalize().unwrap();
        let root = home_dir.as_path().join("winter/versions/hub/1.2.3");
        let entry = root.join("test-target");
        fs::create_dir_all(&entry).unwrap();
        let held = File::open(entry).unwrap();
        // SAFETY: held is an open directory.
        assert_eq!(unsafe { libc::flock(held.as_raw_fd(), libc::LOCK_EX) }, 0);
        let path = home_dir.as_path().to_owned();
        let worker = std::thread::spawn(move || {
            let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
            matches!(cache.begin(&path, &release()), Err(CacheError::Changed))
        });
        let lock = root.join("test-target.lock");
        let deadline = Instant::now() + std::time::Duration::from_secs(5);
        loop {
            if let Ok(probe) = File::open(&lock) {
                // SAFETY: probe is an open file.
                if unsafe { libc::flock(probe.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
                    break;
                }
            }
            assert!(Instant::now() < deadline, "target lock was not acquired");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        fs::rename(&lock, root.join("old-lock")).unwrap();
        fs::write(&lock, "").unwrap();
        drop(held);
        assert!(worker.join().unwrap());
        assert!(root.join("test-target").is_dir());
    }
}
