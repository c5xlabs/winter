//! The read side of [`HostVersionCache`]: enumerates a role's entries, inspects one and holds
//! one, walking every path below the cache home by directory descriptor without following links
//! and without creating anything.

use std::ffi::{CString, OsStr, OsString};
use std::fs::File;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::path::{Component, Path, PathBuf};
use std::thread;
use std::time::Instant;

use super::HostVersionCache;
use crate::dispatch::{Fault, entry_dir, validate};
use crate::selection::read_table;
use crate::versions::{CacheError, CacheView, Entry, EntryFault, HeldEntry, compare_versions};
use crate::{ConfigFiles, Limits, Release, Role, Version};

const MANIFEST: &str = "component.toml";

/// A manifest larger than this is refused rather than read.
const MANIFEST_LIMIT: u64 = 1 << 20;

/// How every directory below the cache home is opened.
const DIR_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;

/// How the manifest is opened: never through a link, and never blocking on a FIFO.
const FILE_FLAGS: libc::c_int =
    libc::O_RDONLY | libc::O_NOFOLLOW | libc::O_CLOEXEC | libc::O_NONBLOCK;

impl CacheView for HostVersionCache<'_> {
    fn versions(
        &self,
        home: &Path,
        role: Role,
        target: &'static str,
    ) -> Result<Vec<Version>, CacheError> {
        validate_target(home, target)?;
        let names = ["winter", "versions", role.name()];
        let root = names
            .iter()
            .fold(home.to_owned(), |path, name| path.join(name));
        let dir = match locate(home, &names)? {
            Located::Absent => return Ok(Vec::new()),
            Located::Unsafe(path) => return Err(CacheError::Invalid(EntryFault::UnsafePath(path))),
            Located::Dir(dir) => dir,
        };
        let mut found = Vec::new();
        for name in list(&dir, &root)? {
            let Some(version) = name.to_str().and_then(|name| Version::parse(name).ok()) else {
                continue;
            };
            let path = root.join(&name);
            let io = |error| CacheError::Io(path.clone(), error);
            match step(dir.as_raw_fd(), &name).map_err(io)? {
                Step::Absent => {}
                // A linked version directory is reported so inspection can refuse it.
                Step::Unsafe(mode) if is(mode, libc::S_IFLNK) => found.push(version),
                Step::Unsafe(_) => {}
                Step::Open(version_dir) => {
                    match lstat_at(version_dir.as_raw_fd(), OsStr::new(target)) {
                        Ok(_) => found.push(version),
                        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {}
                        Err(error) => return Err(CacheError::Io(path.join(target), error)),
                    }
                }
            }
        }
        found.sort_by(|a, b| compare_versions(b, a));
        Ok(found)
    }

    fn inspect(&self, home: &Path, release: &Release) -> Result<Entry, CacheError> {
        self.inspect_entry(home, release, &|| {})
    }

    fn hold(&self, home: &Path, release: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        Ok(Box::new(self.hold_entry(home, release, &|| {})?))
    }
}

impl HostVersionCache<'_> {
    /// Inspects the entry; `opened` runs between opening the directory and checking it.
    pub(super) fn inspect_entry(
        &self,
        home: &Path,
        release: &Release,
        opened: &dyn Fn(),
    ) -> Result<Entry, CacheError> {
        validate_target(home, release.target)?;
        let path = entry_dir(home, release.role, &release.version, release.target);
        let dir = match locate(home, &entry_names(release))? {
            Located::Absent => return Ok(Entry::Absent),
            Located::Unsafe(path) => return Ok(Entry::Invalid(EntryFault::UnsafePath(path))),
            Located::Dir(dir) => dir,
        };
        opened();
        Ok(match check(&dir, &path, release)? {
            Ok(checked) => Entry::Ready(path.join(checked.executable)),
            Err(fault) => Entry::Invalid(fault),
        })
    }

    /// Holds the entry; `opened` runs between opening the directory and locking it.
    fn hold_entry(
        &self,
        home: &Path,
        release: &Release,
        opened: &dyn Fn(),
    ) -> Result<Held, CacheError> {
        validate_target(home, release.target)?;
        let path = std::path::absolute(entry_dir(
            home,
            release.role,
            &release.version,
            release.target,
        ))
        .map_err(|error| CacheError::Io(home.to_owned(), error))?;
        let names = entry_names(release);
        let dir = match locate(home, &names)? {
            Located::Absent => return Err(CacheError::Missing),
            Located::Unsafe(path) => return Err(CacheError::Invalid(EntryFault::UnsafePath(path))),
            Located::Dir(dir) => dir,
        };
        opened();
        lock_shared(&dir, &path, &self.limits)?;
        let held = fstat(dir.as_raw_fd()).map_err(|error| CacheError::Io(path.clone(), error))?;
        match locate(home, &names)? {
            Located::Dir(published) => {
                let now = fstat(published.as_raw_fd())
                    .map_err(|error| CacheError::Io(path.clone(), error))?;
                if (now.st_dev, now.st_ino) != (held.st_dev, held.st_ino) {
                    return Err(CacheError::Changed);
                }
            }
            Located::Absent | Located::Unsafe(_) => return Err(CacheError::Changed),
        }
        let checked = check(&dir, &path, release)?.map_err(CacheError::Invalid)?;
        Ok(Held {
            release: release.clone(),
            executable: path.join(&checked.executable),
            manifest: ManifestFile {
                path: path.join(MANIFEST),
                bytes: checked.manifest,
            },
            _guard: dir,
        })
    }
}

/// The shared entry check of a tree not yet published, against the release it is to become.
pub(super) fn check_staged(
    staged: &Path,
    release: &Release,
) -> Result<Result<(), EntryFault>, CacheError> {
    let dir = open_at(libc::AT_FDCWD, staged.as_os_str(), DIR_FLAGS)
        .map_err(|error| CacheError::Io(staged.to_owned(), error))?;
    Ok(check(&dir, staged, release)?.map(|_| ()))
}

fn validate_target(home: &Path, target: &str) -> Result<(), CacheError> {
    if target.is_empty()
        || target == "."
        || target == ".."
        || target.as_bytes().contains(&b'/')
        || target.as_bytes().contains(&0)
    {
        return Err(CacheError::Invalid(EntryFault::UnsafePath(
            home.join(target),
        )));
    }
    Ok(())
}

fn entry_names(release: &Release) -> [&str; 5] {
    [
        "winter",
        "versions",
        release.role.name(),
        release.version.as_str(),
        release.target,
    ]
}

/// A held entry: the locked directory, its checked manifest and its executable.
struct Held {
    release: Release,
    executable: PathBuf,
    manifest: ManifestFile,
    /// Closing the directory releases the shared lock.
    _guard: OwnedFd,
}

impl HeldEntry for Held {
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

/// The bytes of one manifest read under the guard; every other path is refused.
struct ManifestFile {
    path: PathBuf,
    bytes: Vec<u8>,
}

impl ConfigFiles for ManifestFile {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        if path == self.path {
            Ok(self.bytes.clone())
        } else {
            Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{} is outside the held entry", path.display()),
            ))
        }
    }
}

/// Takes the shared lock on `dir`, polling until `lock_wait` has passed.
fn lock_shared(dir: &OwnedFd, path: &Path, limits: &Limits) -> Result<(), CacheError> {
    let started = Instant::now();
    loop {
        // SAFETY: flock takes no pointers, and `dir` is open.
        if unsafe { libc::flock(dir.as_raw_fd(), libc::LOCK_SH | libc::LOCK_NB) } == 0 {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        match error.kind() {
            io::ErrorKind::WouldBlock => {}
            io::ErrorKind::Interrupted => continue,
            _ => return Err(CacheError::Io(path.to_owned(), error)),
        }
        if started.elapsed() >= limits.lock_wait {
            return Err(CacheError::Busy(path.to_owned()));
        }
        thread::sleep(limits.lock_poll);
    }
}

/// What the shared entry check accepted.
struct Checked {
    manifest: Vec<u8>,
    executable: PathBuf,
}

/// The shared entry check of an opened entry directory. The outer error is an I/O fault, never
/// evidence about the entry; the inner one is why the entry cannot be used.
fn check(
    dir: &OwnedFd,
    path: &Path,
    release: &Release,
) -> Result<Result<Checked, EntryFault>, CacheError> {
    let manifest_path = path.join(MANIFEST);
    let io = |error| CacheError::Io(manifest_path.clone(), error);
    let file = match open_at(dir.as_raw_fd(), OsStr::new(MANIFEST), FILE_FLAGS) {
        Ok(file) => file,
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {
            return Ok(Err(EntryFault::Manifest(format!("{MANIFEST} is missing"))));
        }
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => {
            return Ok(Err(EntryFault::UnsafePath(manifest_path)));
        }
        Err(error) => return Err(io(error)),
    };
    let stat = fstat(file.as_raw_fd()).map_err(io)?;
    if is(stat.st_mode, libc::S_IFLNK) {
        return Ok(Err(EntryFault::UnsafePath(manifest_path)));
    }
    if !is(stat.st_mode, libc::S_IFREG) {
        return Ok(Err(EntryFault::Manifest(format!(
            "{MANIFEST} is not a regular file"
        ))));
    }
    let mut bytes = Vec::new();
    File::from(file)
        .take(MANIFEST_LIMIT + 1)
        .read_to_end(&mut bytes)
        .map_err(io)?;
    if bytes.len() as u64 > MANIFEST_LIMIT {
        return Ok(Err(EntryFault::Manifest(format!(
            "{MANIFEST} is larger than {MANIFEST_LIMIT} bytes"
        ))));
    }
    let view = ManifestFile {
        path: manifest_path.clone(),
        bytes,
    };
    let table = match read_table(&view, &manifest_path) {
        Ok(Some(table)) => table,
        Ok(None) => return Ok(Err(EntryFault::Manifest(format!("{MANIFEST} is missing")))),
        Err(reason) => return Ok(Err(EntryFault::Manifest(reason))),
    };
    let relative = match validate(
        &table,
        release.role.name(),
        release.version.as_str(),
        release.target,
    ) {
        Ok(relative) => relative,
        Err(Fault::Handoff(declared)) => return Ok(Err(EntryFault::Handoff(declared))),
        Err(Fault::Invalid(reason)) => return Ok(Err(EntryFault::Manifest(reason))),
    };
    if let Err(fault) = executable(dir, path, &relative)? {
        return Ok(Err(fault));
    }
    Ok(Ok(Checked {
        manifest: view.bytes,
        executable: relative,
    }))
}

/// Walks `relative` below `dir` without following links and requires a regular, executable
/// final file. Nothing is run.
fn executable(
    dir: &OwnedFd,
    path: &Path,
    relative: &Path,
) -> Result<Result<(), EntryFault>, CacheError> {
    let full = path.join(relative);
    let mut names = Vec::new();
    for component in relative.components() {
        match component {
            Component::Normal(name) => names.push(name),
            _ => return Ok(Err(EntryFault::UnsafePath(full))),
        }
    }
    let Some((last, parents)) = names.split_last() else {
        return Ok(Err(EntryFault::UnsafePath(full)));
    };
    let io = |error| CacheError::Io(full.clone(), error);
    let mut opened: Option<OwnedFd> = None;
    for name in parents {
        let parent = opened.as_ref().unwrap_or(dir).as_raw_fd();
        opened = Some(match step(parent, name).map_err(io)? {
            Step::Open(next) => next,
            Step::Absent => return Ok(Err(EntryFault::Executable(full))),
            Step::Unsafe(mode) if is(mode, libc::S_IFLNK) => {
                return Ok(Err(EntryFault::UnsafePath(full)));
            }
            Step::Unsafe(_) => return Ok(Err(EntryFault::Executable(full))),
        });
    }
    let parent = opened.as_ref().unwrap_or(dir).as_raw_fd();
    let stat = match lstat_at(parent, last) {
        Ok(stat) => stat,
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => {
            return Ok(Err(EntryFault::Executable(full)));
        }
        Err(error) => return Err(io(error)),
    };
    if is(stat.st_mode, libc::S_IFLNK) {
        return Ok(Err(EntryFault::UnsafePath(full)));
    }
    if !is(stat.st_mode, libc::S_IFREG) {
        return Ok(Err(EntryFault::Executable(full)));
    }
    let name = c_name(last).map_err(io)?;
    // SAFETY: `name` is a valid C string and `parent` is an open directory.
    if unsafe { libc::faccessat(parent, name.as_ptr(), libc::X_OK, libc::AT_EACCESS) } != 0 {
        let error = io::Error::last_os_error();
        return match error.raw_os_error() {
            Some(libc::EACCES) => Ok(Err(EntryFault::Executable(full))),
            _ => Err(io(error)),
        };
    }
    Ok(Ok(()))
}

/// Where walking a path below the cache home ended.
enum Located {
    Absent,
    Unsafe(PathBuf),
    Dir(OwnedFd),
}

/// Opens `home`, then each of `names` below it as a directory without following links.
fn locate(home: &Path, names: &[&str]) -> Result<Located, CacheError> {
    let io = |path: &Path, error| CacheError::Io(path.to_owned(), error);
    let mut path = home.to_owned();
    let home_name = c_name(home.as_os_str()).map_err(|error| io(home, error))?;
    let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC;
    // SAFETY: `home_name` is a valid C string.
    let fd = unsafe { libc::open(home_name.as_ptr(), flags) };
    let mut dir = if fd >= 0 {
        // SAFETY: `fd` was just opened and is owned by nothing else.
        unsafe { OwnedFd::from_raw_fd(fd) }
    } else {
        let error = io::Error::last_os_error();
        if error.raw_os_error() == Some(libc::ENOENT) {
            return Ok(Located::Absent);
        }
        return Err(io(home, error));
    };
    for name in names {
        path.push(name);
        dir = match step(dir.as_raw_fd(), OsStr::new(name)).map_err(|error| io(&path, error))? {
            Step::Open(next) => next,
            Step::Absent => return Ok(Located::Absent),
            Step::Unsafe(_) => return Ok(Located::Unsafe(path)),
        };
    }
    Ok(Located::Dir(dir))
}

/// What opening one directory component found.
enum Step {
    Open(OwnedFd),
    Absent,
    /// A link or something other than a directory, with its file type.
    Unsafe(libc::mode_t),
}

fn step(dir: RawFd, name: &OsStr) -> io::Result<Step> {
    match open_at(dir, name, DIR_FLAGS) {
        Ok(fd) => Ok(Step::Open(fd)),
        Err(error) if error.raw_os_error() == Some(libc::ENOENT) => Ok(Step::Absent),
        Err(error) if matches!(error.raw_os_error(), Some(libc::ELOOP | libc::ENOTDIR)) => {
            match lstat_at(dir, name) {
                Ok(stat) => Ok(Step::Unsafe(stat.st_mode)),
                Err(again) if again.raw_os_error() == Some(libc::ENOENT) => Ok(Step::Absent),
                Err(again) => Err(again),
            }
        }
        Err(error) => Err(error),
    }
}

fn is(mode: libc::mode_t, kind: libc::mode_t) -> bool {
    mode & libc::S_IFMT == kind
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::Error::from(io::ErrorKind::InvalidInput))
}

fn open_at(dir: RawFd, name: &OsStr, flags: libc::c_int) -> io::Result<OwnedFd> {
    let name = c_name(name)?;
    loop {
        // SAFETY: `name` is a valid C string and `dir` is an open directory.
        let fd = unsafe { libc::openat(dir, name.as_ptr(), flags) };
        if fd >= 0 {
            // SAFETY: `fd` was just opened and is owned by nothing else.
            return Ok(unsafe { OwnedFd::from_raw_fd(fd) });
        }
        let error = io::Error::last_os_error();
        if error.kind() != io::ErrorKind::Interrupted {
            return Err(error);
        }
    }
}

fn lstat_at(dir: RawFd, name: &OsStr) -> io::Result<libc::stat> {
    let name = c_name(name)?;
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `name` is a valid C string and `stat` is writable for one `stat`.
    if unsafe {
        libc::fstatat(
            dir,
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded and filled `stat`.
    Ok(unsafe { stat.assume_init() })
}

fn fstat(fd: RawFd) -> io::Result<libc::stat> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: `stat` is writable for one `stat`.
    if unsafe { libc::fstat(fd, stat.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstat succeeded and filled `stat`.
    Ok(unsafe { stat.assume_init() })
}

/// The names in `dir`, read through a duplicate of its descriptor.
fn list(dir: &OwnedFd, path: &Path) -> Result<Vec<OsString>, CacheError> {
    let io = |error| CacheError::Io(path.to_owned(), error);
    // SAFETY: duplicating an open descriptor takes no pointers.
    let copy = unsafe { libc::fcntl(dir.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 0) };
    if copy < 0 {
        return Err(io(io::Error::last_os_error()));
    }
    // SAFETY: `copy` is an open directory descriptor the stream now owns.
    let stream = unsafe { libc::fdopendir(copy) };
    if stream.is_null() {
        let error = io::Error::last_os_error();
        // SAFETY: the stream did not take `copy`.
        unsafe { libc::close(copy) };
        return Err(io(error));
    }
    // SAFETY: `stream` is open; the duplicate shares the original's offset.
    unsafe { libc::rewinddir(stream) };
    let mut names = Vec::new();
    let result = loop {
        // SAFETY: errno is thread-local and writable.
        unsafe { *errno() = 0 };
        // SAFETY: `stream` is open.
        let item = unsafe { libc::readdir(stream) };
        if item.is_null() {
            // SAFETY: errno is thread-local and readable.
            let code = unsafe { *errno() };
            break if code == 0 {
                Ok(())
            } else {
                Err(io::Error::from_raw_os_error(code))
            };
        }
        // SAFETY: `item` points at an entry whose name is NUL-terminated.
        let name = unsafe { std::ffi::CStr::from_ptr((*item).d_name.as_ptr()) };
        let name = name.to_bytes();
        if name != b"." && name != b".." {
            names.push(OsString::from_vec(name.to_vec()));
        }
    };
    // SAFETY: `stream` is open and closed once.
    unsafe { libc::closedir(stream) };
    result.map(|()| names).map_err(io)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
unsafe fn errno() -> *mut libc::c_int {
    // SAFETY: the caller only dereferences the thread's own errno.
    unsafe { libc::__errno_location() }
}

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "freebsd"))]
unsafe fn errno() -> *mut libc::c_int {
    // SAFETY: the caller only dereferences the thread's own errno.
    unsafe { libc::__error() }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::time::Duration;

    use super::*;
    use crate::HostFiles;
    use crate::test_gate::leasing;

    const TARGET: &str = "test-target";

    fn release() -> Release {
        Release {
            role: Role::Hub,
            version: Version::parse("1.2.3").unwrap(),
            target: TARGET,
        }
    }

    /// Writes a valid entry for `release()` under `home` and returns its directory.
    fn entry(home: &Path, executable: &str) -> PathBuf {
        let dir = home.join("winter/versions/hub/1.2.3").join(TARGET);
        fs::create_dir_all(&dir).unwrap();
        fs::write(
            dir.join(MANIFEST),
            format!(
                "role = \"hub\"\nversion = \"1.2.3\"\ntarget = \"{TARGET}\"\nhandoff = 1\n\
                 executable = \"{executable}\"\n"
            ),
        )
        .unwrap();
        let file = dir.join(executable);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, "#!/bin/sh\nexit 0\n").unwrap();
        fs::set_permissions(&file, fs::Permissions::from_mode(0o755)).unwrap();
        dir
    }

    fn limits(wait: u64) -> Limits {
        Limits {
            lock_wait: Duration::from_millis(wait),
            lock_poll: Duration::from_millis(10),
            ..Limits::DEFAULT
        }
    }

    fn flock(path: &Path, operation: libc::c_int) -> OwnedFd {
        let file = File::open(path).unwrap();
        // SAFETY: flock takes no pointers, and `file` is open.
        assert_eq!(
            unsafe { libc::flock(file.as_raw_fd(), operation | libc::LOCK_NB) },
            0
        );
        file.into()
    }

    #[test]
    fn default_wait_poll_and_descriptor_flags_match_the_system_contract() {
        let _gate = leasing();
        assert_eq!(Limits::DEFAULT.lock_wait, Duration::from_secs(300));
        assert_eq!(Limits::DEFAULT.lock_poll, Duration::from_millis(100));
        for flag in [libc::O_DIRECTORY, libc::O_NOFOLLOW, libc::O_CLOEXEC] {
            assert_eq!(DIR_FLAGS & flag, flag);
        }
        for flag in [libc::O_NOFOLLOW, libc::O_CLOEXEC, libc::O_NONBLOCK] {
            assert_eq!(FILE_FLAGS & flag, flag);
        }
        assert_eq!(DIR_FLAGS & libc::O_ACCMODE, libc::O_RDONLY);
        assert_eq!(FILE_FLAGS & libc::O_ACCMODE, libc::O_RDONLY);
        let home = tempfile::tempdir().unwrap();
        entry(home.path(), "bin/winter-hub");
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let held = cache.hold_entry(home.path(), &release(), &|| {}).unwrap();
        let fd = held._guard.as_raw_fd();
        // SAFETY: fcntl reads the flags of an open descriptor.
        let descriptor = unsafe { libc::fcntl(fd, libc::F_GETFD) };
        assert_eq!(descriptor & libc::FD_CLOEXEC, libc::FD_CLOEXEC);
        // SAFETY: as above.
        let status = unsafe { libc::fcntl(fd, libc::F_GETFL) };
        assert_eq!(status & libc::O_ACCMODE, libc::O_RDONLY);
    }

    #[test]
    fn an_exclusive_holder_makes_hold_busy_within_the_injected_wait() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let dir = entry(home.path(), "winter-hub");
        let exclusive = flock(&dir, libc::LOCK_EX);
        let cache = HostVersionCache::new(&HostFiles, limits(60));
        let started = Instant::now();
        match cache.hold_entry(home.path(), &release(), &|| {}) {
            Err(CacheError::Busy(path)) => assert_eq!(path, dir),
            other => panic!("expected busy, got {:?}", other.map(|_| ())),
        }
        let waited = started.elapsed();
        assert!(waited >= Duration::from_millis(60) && waited < Duration::from_secs(5));
        // A shared holder does not block another.
        drop(exclusive);
        let _shared = flock(&dir, libc::LOCK_SH);
        assert!(cache.hold_entry(home.path(), &release(), &|| {}).is_ok());
    }

    #[test]
    fn a_holder_released_within_the_wait_is_waited_for() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let dir = entry(home.path(), "winter-hub");
        let exclusive = flock(&dir, libc::LOCK_EX);
        let release_later = thread::spawn(move || {
            thread::sleep(Duration::from_millis(50));
            drop(exclusive);
        });
        let cache = HostVersionCache::new(&HostFiles, limits(5_000));
        let held = cache.hold_entry(home.path(), &release(), &|| {}).unwrap();
        release_later.join().unwrap();
        assert_eq!(held.executable, dir.join("winter-hub"));
    }

    #[test]
    fn a_directory_exchanged_before_the_lock_is_changed() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let dir = entry(home.path(), "winter-hub");
        let aside = home.path().join("aside");
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let exchange = || {
            fs::rename(&dir, &aside).unwrap();
            entry(home.path(), "winter-hub");
        };
        assert!(matches!(
            cache.hold_entry(home.path(), &release(), &exchange),
            Err(CacheError::Changed)
        ));
        let remove = || fs::remove_dir_all(&dir).unwrap();
        assert!(matches!(
            cache.hold_entry(home.path(), &release(), &remove),
            Err(CacheError::Changed)
        ));
    }

    #[test]
    fn linked_home_is_readable_but_links_below_it_are_refused() {
        use std::os::unix::fs::symlink;
        let _gate = leasing();
        let fixture = tempfile::tempdir().unwrap();
        let home = fixture.path().join("home");
        fs::create_dir(&home).unwrap();
        entry(&home, "winter-hub");
        let link = fixture.path().join("link");
        symlink(&home, &link).unwrap();
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        assert_eq!(cache.versions(&link, Role::Hub, TARGET).unwrap().len(), 1);
        assert!(matches!(
            cache.inspect(&link, &release()).unwrap(),
            Entry::Ready(_)
        ));
        drop(cache.hold(&link, &release()).unwrap());
        fs::rename(home.join("winter"), home.join("real-winter")).unwrap();
        symlink(home.join("real-winter"), home.join("winter")).unwrap();
        assert!(matches!(
            cache.versions(&link, Role::Hub, TARGET),
            Err(CacheError::Invalid(EntryFault::UnsafePath(_)))
        ));
        assert!(matches!(
            cache.inspect(&link, &release()).unwrap(),
            Entry::Invalid(EntryFault::UnsafePath(_))
        ));
        assert!(matches!(
            cache.hold(&link, &release()),
            Err(CacheError::Invalid(EntryFault::UnsafePath(_)))
        ));
    }
}

mod retirement;
pub(super) use retirement::{installer_lock, installer_sweep};
