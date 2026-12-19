//! The host adapter of the version cache: judges an entry by the shared entry check, fetches a
//! release under a lock, unpacks it into staging, checks it the same way and publishes it by one
//! rename.

use std::cell::Cell;
use std::ffi::OsStr;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Component, Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::Instant;

use lzma_rust2::XzReader;
use sha2::{Digest, Sha256};

use super::{
    InstallError, InstallOutcome, Limits, Release, ReleaseSource, SourceError, VersionCache,
};
use crate::dispatch::{Fault, HANDOFF, entry_dir, validate};
use crate::selection::{ConfigFiles, read_table};
use crate::versions::{CacheError, Entry, EntryFault};

mod view;

static NEXT_STAGING: AtomicU64 = AtomicU64::new(0);

/// The adapter of [`VersionCache`] over the host filesystem.
///
/// An entry is judged by the shared entry check, which follows no link below the cache home, and
/// is never rewritten or removed once it is anything but absent. A release is fetched under `<target>.lock` into a staging directory that
/// only a holder of that lock creates, and becomes an entry by one rename.
pub struct HostVersionCache<'a> {
    files: &'a dyn ConfigFiles,
    limits: Limits,
    durability: Box<dyn Durability + 'a>,
    /// Runs while a judgement has the entry open and unchecked, apart so a test can retire it
    /// there.
    judging: Box<dyn Fn() + 'a>,
}

impl<'a> HostVersionCache<'a> {
    /// A cache that reads a fetched release's declaration through `files` and fetches within
    /// `limits`.
    pub fn new(files: &'a dyn ConfigFiles, limits: Limits) -> Self {
        Self::with_durability(files, limits, Box::new(HostDurability))
    }

    fn with_durability(
        files: &'a dyn ConfigFiles,
        limits: Limits,
        durability: Box<dyn Durability + 'a>,
    ) -> Self {
        Self {
            files,
            limits,
            durability,
            judging: Box::new(|| {}),
        }
    }
}

/// The steps that make a staged tree durable and visible, apart so a test can fail each.
trait Durability {
    /// Flushes every directory under `dir`, `dir` included. Files are flushed as they are
    /// written, since a file's mode may leave it unopenable afterwards.
    fn sync_dirs(&self, dir: &Path) -> io::Result<()>;
    /// Moves the staged entry to its final path by one rename.
    fn publish(&self, staged: &Path, entry: &Path) -> io::Result<()>;
    /// Flushes the directory that now holds the published entry.
    fn sync_dir(&self, dir: &Path) -> io::Result<()>;
}

struct HostDurability;

impl Durability for HostDurability {
    fn sync_dirs(&self, dir: &Path) -> io::Result<()> {
        for item in fs::read_dir(dir)? {
            let item = item?;
            if item.file_type()?.is_dir() {
                self.sync_dirs(&item.path())?;
            }
        }
        File::open(dir)?.sync_all()
    }

    fn publish(&self, staged: &Path, entry: &Path) -> io::Result<()> {
        fs::rename(staged, entry)
    }

    fn sync_dir(&self, dir: &Path) -> io::Result<()> {
        File::open(dir)?.sync_all()
    }
}

/// What judging an entry found.
enum Judgement {
    Absent,
    Present,
}

/// Where one release lives and what it is called there.
struct Place<'r> {
    release: &'r Release,
    home: PathBuf,
    /// The version directory.
    root: PathBuf,
    entry: PathBuf,
    lock: PathBuf,
}

impl<'r> Place<'r> {
    fn new(release: &'r Release, cache_home: &Path) -> Self {
        let entry = entry_dir(cache_home, release.role, &release.version, release.target);
        let root = entry
            .parent()
            .expect("an entry directory has a parent")
            .to_owned();
        let lock = root.join(format!("{}.lock", release.target));
        Self {
            release,
            home: cache_home.to_owned(),
            root,
            entry,
            lock,
        }
    }

    fn cache_error(&self, path: &Path, cause: io::Error) -> InstallError {
        InstallError::Cache {
            release: self.release.clone(),
            path: path.to_owned(),
            cause,
        }
    }

    fn unusable(&self, reason: impl Into<String>) -> InstallError {
        InstallError::Unusable {
            release: self.release.clone(),
            reason: reason.into(),
        }
    }

    /// A fault that kept the entry check from answering.
    fn check_error(&self, path: &Path, error: CacheError) -> InstallError {
        match error {
            CacheError::Invalid(EntryFault::UnsafePath(unsafe_path)) => {
                self.unsafe_entry(unsafe_path)
            }
            other => {
                let (path, cause) = io_fault(other, path);
                self.cache_error(&path, cause)
            }
        }
    }

    fn unsafe_entry(&self, path: PathBuf) -> InstallError {
        InstallError::UnsafeEntry {
            release: self.release.clone(),
            dir: self.entry.clone(),
            path,
        }
    }

    fn staging_prefix(&self) -> String {
        format!(".staging-{}-", self.release.target)
    }
}

impl VersionCache for HostVersionCache<'_> {
    fn install(
        &self,
        release: &Release,
        cache_home: &Path,
        source: &dyn ReleaseSource,
    ) -> Result<InstallOutcome, InstallError> {
        let place = Place::new(release, cache_home);
        let initial = match self.judge(&place) {
            Err(error @ InstallError::InvalidEntry { .. }) => {
                // Retirement holds this lock while detaching an entry. Re-observe under
                // it before deciding that an interrupted observation was corruption.
                match OpenOptions::new()
                    .write(true)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                    .open(&place.lock)
                {
                    Ok(file) => {
                        let _lock = self.wait_lock(&place, file)?;
                        self.judge(&place)?
                    }
                    Err(open_error) if open_error.kind() == io::ErrorKind::NotFound => {
                        return Err(error);
                    }
                    Err(open_error) => return Err(place.cache_error(&place.lock, open_error)),
                }
            }
            result => result?,
        };
        if let Judgement::Present = initial {
            sweep_if_free(&place);
            return Ok(InstallOutcome::AlreadyPresent);
        }
        // Before any write, so an unknown version leaves nothing behind.
        let sum = source
            .checksum(release)
            .map_err(|cause| source_failure(&place, cause))?;
        let lock = self.take_lock(&place)?;
        let fetched = match self.judge(&place) {
            Ok(Judgement::Present) => {
                sweep(&place, &lock.0).ok();
                Ok(InstallOutcome::AlreadyPresent)
            }
            Ok(Judgement::Absent) => self.fetch(&place, source, sum, &lock.0),
            Err(error) => Err(error),
        };
        drop(lock);
        fetched
    }
}

impl HostVersionCache<'_> {
    /// Judges the entry by the shared entry check.
    fn judge(&self, place: &Place) -> Result<Judgement, InstallError> {
        let release = place.release;
        let found = self
            .inspect_entry(&place.home, release, &*self.judging)
            .map_err(|error| place.check_error(&place.entry, error))?;
        match found {
            Entry::Absent => Ok(Judgement::Absent),
            Entry::Ready(_) => Ok(Judgement::Present),
            Entry::Invalid(EntryFault::Handoff(declared)) if declared > HANDOFF => {
                Err(InstallError::NeedsNewerWinter {
                    release: release.clone(),
                    entry: Some(place.entry.clone()),
                    declared,
                    supported: HANDOFF,
                })
            }
            Entry::Invalid(EntryFault::UnsafePath(path)) => Err(place.unsafe_entry(path)),
            Entry::Invalid(fault) => Err(InstallError::InvalidEntry {
                release: release.clone(),
                dir: place.entry.clone(),
                reason: fault.to_string(),
            }),
        }
    }

    /// Takes the exclusive lock, polling until `lock_wait` has passed.
    fn take_lock(&self, place: &Place) -> Result<LockHeld, InstallError> {
        let file = view::installer_lock(&place.home, place.release)
            .map_err(|error| place.check_error(&place.lock, error))?;
        self.wait_lock(place, file)
    }

    fn wait_lock(&self, place: &Place, file: File) -> Result<LockHeld, InstallError> {
        let metadata = file
            .metadata()
            .map_err(|error| place.cache_error(&place.lock, error))?;
        if !metadata.is_file() {
            return Err(place.cache_error(
                &place.lock,
                io::Error::new(io::ErrorKind::InvalidInput, "lock is not a regular file"),
            ));
        }
        let started = Instant::now();
        loop {
            match try_flock(&file) {
                Ok(true) => return Ok(LockHeld(file)),
                Ok(false) => {}
                Err(error) => return Err(place.cache_error(&place.lock, error)),
            }
            if started.elapsed() >= self.limits.lock_wait {
                return Err(InstallError::LockTimeout {
                    release: place.release.clone(),
                    lock: place.lock.clone(),
                });
            }
            thread::sleep(self.limits.lock_poll);
        }
    }

    /// Fetches the release into staging and publishes it, holding the lock.
    fn fetch(
        &self,
        place: &Place,
        source: &dyn ReleaseSource,
        sum: [u8; 32],
        lock: &File,
    ) -> Result<InstallOutcome, InstallError> {
        sweep(place, lock).map_err(|(path, error)| place.cache_error(&path, error))?;
        let staging = allocate_staging(place)?;
        let published = self.stage_and_publish(place, source, sum, &staging);
        // The outcome is settled; leftovers are removed by the next sweep when this fails.
        fs::remove_dir_all(&staging).ok();
        published
    }

    fn stage_and_publish(
        &self,
        place: &Place,
        source: &dyn ReleaseSource,
        sum: [u8; 32],
        staging: &Path,
    ) -> Result<InstallOutcome, InstallError> {
        let archive = staging.join("archive.tar.xz");
        self.download(place, source, sum, &archive)?;
        let staged = staging.join("entry");
        self.extract(place, &archive, &staged)?;
        fs::remove_file(&archive).map_err(|error| place.cache_error(&archive, error))?;
        self.write_manifest(place, &staged)?;
        view::check_staged(&staged, place.release)
            .map_err(|error| place.check_error(&staged, error))?
            .map_err(|fault| place.unusable(fault.to_string()))?;
        self.durability
            .sync_dirs(&staged)
            .map_err(|error| place.cache_error(&staged, error))?;
        self.durability
            .publish(&staged, &place.entry)
            .map_err(|error| place.cache_error(&place.entry, error))?;
        // Committed: nothing below rolls back or fails the install.
        let sync_warning = self.durability.sync_dir(&place.root).err();
        Ok(InstallOutcome::Fetched { sync_warning })
    }

    fn download(
        &self,
        place: &Place,
        source: &dyn ReleaseSource,
        sum: [u8; 32],
        archive: &Path,
    ) -> Result<(), InstallError> {
        let file = File::create(archive).map_err(|error| place.cache_error(archive, error))?;
        let mut sink = HashingSink {
            file,
            hash: Sha256::new(),
            written: 0,
            limit: self.limits.archive,
            fault: None,
        };
        let result = source.download(place.release, &mut sink);
        match sink.fault.take() {
            Some(SinkFault::Over) => {
                return Err(place.unusable(format!(
                    "the archive is larger than {} bytes",
                    self.limits.archive
                )));
            }
            Some(SinkFault::Write(error)) => return Err(place.cache_error(archive, error)),
            None => {}
        }
        let url = result.map_err(|cause| source_failure(place, cause))?;
        sink.file
            .flush()
            .map_err(|error| place.cache_error(archive, error))?;
        if sink.hash.finalize().as_slice() != sum {
            return Err(InstallError::ChecksumMismatch {
                release: place.release.clone(),
                url,
            });
        }
        Ok(())
    }

    /// Unpacks `archive` into `staged`, which is the entry's own tree.
    fn extract(&self, place: &Place, archive: &Path, staged: &Path) -> Result<(), InstallError> {
        let file = File::open(archive).map_err(|error| place.cache_error(archive, error))?;
        let memory_kb = u32::try_from(self.limits.decoder_memory / 1024).unwrap_or(u32::MAX);
        let exceeded = Rc::new(Cell::new(false));
        let decoded = CountingReader {
            inner: XzReader::new_mem_limit(file, false, memory_kb),
            count: 0,
            limit: self.limits.extracted,
            exceeded: Rc::clone(&exceeded),
        };
        let unreadable = |error: io::Error| {
            if exceeded.get() {
                place.unusable(format!(
                    "the archive unpacks to more than {} bytes",
                    self.limits.extracted
                ))
            } else {
                place.unusable(format!("the archive cannot be read: {error}"))
            }
        };
        make_dir(staged).map_err(|error| place.cache_error(staged, error))?;
        let root = format!(
            "winter-{}-{}",
            place.release.role.name(),
            place.release.target
        );
        let mut tar = tar::Archive::new(decoded);
        let entries = tar.entries().map_err(unreadable)?;
        for item in entries {
            let mut item = item.map_err(unreadable)?;
            let path = item.path_bytes().into_owned();
            let admitted = admit(item.header().entry_type(), &path, &root)
                .map_err(|reason| place.unusable(reason))?;
            let target = staged.join(&admitted.relative);
            match admitted.kind {
                Admitted::Directory => {
                    make_dir(&target).map_err(|error| place.cache_error(&target, error))?;
                }
                Admitted::File => {
                    let mode = item.header().mode().map_err(unreadable)?;
                    let parent = target.parent().expect("a file is inside the entry");
                    make_dir(parent).map_err(|error| place.cache_error(parent, error))?;
                    match write_file(&target, mode, &mut item) {
                        Ok(()) => {}
                        Err(CopyError::Read(error)) => return Err(unreadable(error)),
                        Err(CopyError::Write(error)) => {
                            return Err(place.cache_error(&target, error));
                        }
                    }
                }
            }
        }
        // Reading to the end checks the stream's own integrity and counts what follows the
        // last entry.
        let mut rest = tar.into_inner();
        io::copy(&mut rest, &mut io::sink()).map_err(unreadable)?;
        Ok(())
    }

    /// Replaces the declaration with the manifest dispatch reads and checks the executable.
    fn write_manifest(&self, place: &Place, staged: &Path) -> Result<(), InstallError> {
        let declaration_path = staged.join("component.toml");
        let declaration = match read_table(self.files, &declaration_path) {
            Ok(Some(table)) => table,
            Ok(None) => return Err(place.unusable("component.toml is missing")),
            Err(reason) => {
                return Err(place.unusable(format!("component.toml is unusable: {reason}")));
            }
        };
        let (Some(handoff), Some(executable)) =
            (declaration.get("handoff"), declaration.get("executable"))
        else {
            return Err(place.unusable("component.toml must declare `handoff` and `executable`"));
        };
        let release = place.release;
        let (role, version) = (release.role.name(), release.version.as_str());
        let mut manifest = toml::Table::new();
        for (key, value) in [
            ("role", role),
            ("version", version),
            ("target", release.target),
        ] {
            manifest.insert(key.to_owned(), toml::Value::String(value.to_owned()));
        }
        manifest.insert("handoff".to_owned(), handoff.clone());
        manifest.insert("executable".to_owned(), executable.clone());
        let relative = match validate(&manifest, role, version, release.target) {
            Ok(relative) => relative,
            Err(Fault::Handoff(declared)) if declared > HANDOFF => {
                return Err(InstallError::NeedsNewerWinter {
                    release: release.clone(),
                    entry: None,
                    declared,
                    supported: HANDOFF,
                });
            }
            Err(Fault::Handoff(declared)) => {
                return Err(place.unusable(format!(
                    "handoff {declared} is not supported; expected {HANDOFF}"
                )));
            }
            Err(Fault::Invalid(reason)) => return Err(place.unusable(reason)),
        };
        let text = manifest_text(role, version, release.target, handoff, executable)
            .ok_or_else(|| place.unusable("`handoff` and `executable` are not plain values"))?;
        let temporary = staged.join("component.toml.tmp");
        write_manifest_file(&temporary, &text)
            .map_err(|error| place.cache_error(&temporary, error))?;
        fs::rename(&temporary, &declaration_path)
            .map_err(|error| place.cache_error(&declaration_path, error))?;

        let executable = staged.join(&relative);
        let meta = match fs::symlink_metadata(&executable) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(place.unusable(format!(
                    "the executable {} is not in the archive",
                    relative.display()
                )));
            }
            Err(error) => return Err(place.cache_error(&executable, error)),
        };
        if !meta.is_file() || meta.permissions().mode() & 0o100 == 0 {
            return Err(place.unusable(format!(
                "the executable {} is not a regular file the owner can execute",
                relative.display()
            )));
        }
        Ok(())
    }
}

fn allocate_staging(place: &Place) -> Result<PathBuf, InstallError> {
    loop {
        let sequence = NEXT_STAGING.fetch_add(1, Ordering::Relaxed);
        let path = place.root.join(format!(
            "{}{}{:020}",
            place.staging_prefix(),
            std::process::id(),
            sequence
        ));
        match fs::create_dir(&path) {
            Ok(()) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(place.cache_error(&path, error)),
        }
    }
}

/// The manifest as TOML text, or `None` when `handoff` or `executable` is not the plain integer
/// or string a manifest holds.
fn manifest_text(
    role: &str,
    version: &str,
    target: &str,
    handoff: &toml::Value,
    executable: &toml::Value,
) -> Option<String> {
    let (toml::Value::Integer(handoff), toml::Value::String(executable)) = (handoff, executable)
    else {
        return None;
    };
    Some(format!(
        "role = {}\nversion = {}\ntarget = {}\nhandoff = {handoff}\nexecutable = {}\n",
        toml_string(role),
        toml_string(version),
        toml_string(target),
        toml_string(executable),
    ))
}

/// `text` as a TOML basic string.
fn toml_string(text: &str) -> String {
    let mut quoted = String::with_capacity(text.len() + 2);
    quoted.push('"');
    for character in text.chars() {
        match character {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            character if character.is_control() => {
                quoted.push_str(&format!("\\u{:04X}", u32::from(character)));
            }
            character => quoted.push(character),
        }
    }
    quoted.push('"');
    quoted
}

fn write_manifest_file(path: &Path, text: &str) -> io::Result<()> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o644)
        .open(path)?;
    file.write_all(text.as_bytes())?;
    file.set_permissions(fs::Permissions::from_mode(0o644))?;
    file.sync_all()
}

/// A failure of the source, as the install reports it. An oversized archive is not a network
/// fault.
fn source_failure(place: &Place, cause: SourceError) -> InstallError {
    if let SourceError::Network {
        bound: Some(super::Bound::Size),
        url,
        ..
    } = &cause
    {
        return place.unusable(format!("the archive at {url} is over the size limit"));
    }
    InstallError::Source {
        release: place.release.clone(),
        cause,
    }
}

/// The exclusive lock; closing the descriptor releases it.
struct LockHeld(
    #[allow(dead_code, reason = "held for its descriptor, which closing releases")] File,
);

/// `flock(LOCK_EX | LOCK_NB)`: whether the lock was taken.
fn try_flock(file: &File) -> io::Result<bool> {
    loop {
        // SAFETY: flock takes no pointers, and `file` is open.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            return Ok(true);
        }
        let error = io::Error::last_os_error();
        match error.raw_os_error() {
            Some(libc::EWOULDBLOCK) => return Ok(false),
            Some(libc::EINTR) => {}
            _ => return Err(error),
        }
    }
}

/// Clears dead staging when the lock file is there and free at once. It never creates the lock
/// file and never fails the install.
fn sweep_if_free(place: &Place) {
    let Ok(file) = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(&place.lock)
    else {
        return;
    };
    if matches!(try_flock(&file), Ok(true)) {
        sweep(place, &file).ok();
    }
}

fn sweep(place: &Place, lock: &File) -> Result<(), (PathBuf, io::Error)> {
    match view::installer_sweep(&place.home, place.release, lock) {
        Ok(()) | Err(CacheError::Invalid(EntryFault::UnsafePath(_))) => Ok(()),
        Err(error) => Err(io_fault(error, &place.root)),
    }
}

/// The path and cause of a cache fault, laid to `fallback` when the fault names no I/O path.
fn io_fault(error: CacheError, fallback: &Path) -> (PathBuf, io::Error) {
    match error {
        CacheError::Io(path, cause) => (path, cause),
        other => (fallback.to_owned(), io::Error::other(other.to_string())),
    }
}

/// Writes what a source streams, hashing it and refusing more than `limit` bytes.
struct HashingSink {
    file: File,
    hash: Sha256,
    written: u64,
    limit: u64,
    fault: Option<SinkFault>,
}

enum SinkFault {
    Over,
    Write(io::Error),
}

impl Write for HashingSink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let total = self.written.saturating_add(buf.len() as u64);
        if total > self.limit {
            self.fault = Some(SinkFault::Over);
            return Err(io::Error::other("the archive is over the size limit"));
        }
        match self.file.write(buf) {
            Ok(count) => {
                self.hash.update(&buf[..count]);
                self.written += count as u64;
                Ok(count)
            }
            Err(error) => {
                self.fault = Some(SinkFault::Write(io::Error::new(
                    error.kind(),
                    error.to_string(),
                )));
                Err(error)
            }
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}

/// Counts what the decoder yields and refuses more than `limit` bytes.
struct CountingReader<R> {
    inner: R,
    count: u64,
    limit: u64,
    exceeded: Rc<Cell<bool>>,
}

impl<R: Read> Read for CountingReader<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let count = self.inner.read(buf)?;
        self.count += count as u64;
        if self.count > self.limit {
            self.exceeded.set(true);
            return Err(io::Error::other("the archive unpacks past its size limit"));
        }
        Ok(count)
    }
}

/// What an archive entry becomes.
#[derive(Debug, PartialEq, Eq)]
enum Admitted {
    File,
    Directory,
}

#[derive(Debug, PartialEq, Eq)]
struct Admission {
    kind: Admitted,
    /// The path inside the entry; empty for the entry itself.
    relative: PathBuf,
}

/// Decides whether an archive entry may be unpacked, and where. Only regular files and
/// directories under the one top-level directory `root` are admitted.
fn admit(kind: tar::EntryType, path: &[u8], root: &str) -> Result<Admission, String> {
    let kind = match kind {
        tar::EntryType::Regular => Admitted::File,
        tar::EntryType::Directory => Admitted::Directory,
        other => {
            return Err(format!(
                "the archive holds {} {:?}, which is neither a file nor a directory",
                kind_name(other),
                String::from_utf8_lossy(path)
            ));
        }
    };
    let relative = confine(path, root)?;
    if kind == Admitted::File && relative.as_os_str().is_empty() {
        return Err(format!("the archive's top-level entry {root} is a file"));
    }
    Ok(Admission { kind, relative })
}

fn kind_name(kind: tar::EntryType) -> &'static str {
    match kind {
        tar::EntryType::Symlink => "a symbolic link",
        tar::EntryType::Link => "a hard link",
        tar::EntryType::Char => "a character device",
        tar::EntryType::Block => "a block device",
        tar::EntryType::Fifo => "a fifo",
        _ => "an entry of an unsupported kind",
    }
}

/// `path` relative to the top-level directory `root`, or why it lies outside it.
fn confine(path: &[u8], root: &str) -> Result<PathBuf, String> {
    let outside = || {
        format!(
            "the archive path {:?} is not inside {root}/",
            String::from_utf8_lossy(path)
        )
    };
    let mut components = Path::new(OsStr::from_bytes(path)).components();
    if components.next() != Some(Component::Normal(OsStr::new(root))) {
        return Err(outside());
    }
    let mut relative = PathBuf::new();
    for component in components {
        match component {
            Component::Normal(part) => relative.push(part),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(outside());
            }
        }
    }
    Ok(relative)
}

/// An unpacked file's mode: setuid, setgid, sticky and group and world write are cleared.
fn masked(mode: u32) -> u32 {
    mode & 0o755
}

/// Creates `dir` and any missing ancestor below the staged tree with mode `0o755`.
fn make_dir(dir: &Path) -> io::Result<()> {
    match fs::create_dir(dir) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            if let Some(parent) = dir.parent() {
                make_dir(parent)?;
            }
            fs::create_dir(dir)?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists && dir.is_dir() => {
            return Ok(());
        }
        Err(error) => return Err(error),
    }
    fs::set_permissions(dir, fs::Permissions::from_mode(0o755))
}

enum CopyError {
    Read(io::Error),
    Write(io::Error),
}

/// Writes a new file at `path` with the masked `mode` and the bytes of `from`, applying no
/// owner, time or extended attribute.
fn write_file(path: &Path, mode: u32, from: &mut dyn Read) -> Result<(), CopyError> {
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(CopyError::Write)?;
    let mut buffer = [0u8; 32 * 1024];
    loop {
        let count = from.read(&mut buffer).map_err(CopyError::Read)?;
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count]).map_err(CopyError::Write)?;
    }
    file.set_permissions(fs::Permissions::from_mode(masked(mode)))
        .map_err(CopyError::Write)?;
    // Through the descriptor, which stays usable whatever mode the file now has.
    file.sync_all().map_err(CopyError::Write)
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::path::Path;

    use lzma_rust2::{XzOptions, XzWriter};

    use super::*;
    use crate::dispatch::Role;
    use crate::selection::{HostFiles, Version};
    use crate::test_gate::leasing;

    const TARGET: &str = "test-target";

    /// Fails the named steps and otherwise behaves as the host does.
    #[derive(Default)]
    struct Failing {
        sync_dirs: bool,
        publish: bool,
        sync_dir: bool,
        steps: RefCell<Vec<&'static str>>,
    }

    impl Durability for &Failing {
        fn sync_dirs(&self, dir: &Path) -> io::Result<()> {
            self.steps.borrow_mut().push("sync_dirs");
            if self.sync_dirs {
                return Err(io::Error::other("staged sync failed"));
            }
            HostDurability.sync_dirs(dir)
        }

        fn publish(&self, staged: &Path, entry: &Path) -> io::Result<()> {
            self.steps.borrow_mut().push("publish");
            if self.publish {
                return Err(io::Error::other("rename failed"));
            }
            HostDurability.publish(staged, entry)
        }

        fn sync_dir(&self, dir: &Path) -> io::Result<()> {
            self.steps.borrow_mut().push("sync_dir");
            if self.sync_dir {
                return Err(io::Error::other("parent sync failed"));
            }
            HostDurability.sync_dir(dir)
        }
    }

    /// A release archive: the top-level directory, an executable and the declaration.
    fn archive() -> Vec<u8> {
        archive_with(&[])
    }

    fn archive_with(extra: &[(&str, u32)]) -> Vec<u8> {
        archive_declaring("handoff = 1\nexecutable = \"winter-hub\"\n", extra)
    }

    fn archive_declaring(declaration: &str, extra: &[(&str, u32)]) -> Vec<u8> {
        let root = format!("winter-hub-{TARGET}");
        let mut tar =
            tar::Builder::new(XzWriter::new(Vec::new(), XzOptions::with_preset(0)).unwrap());
        let mut add = |path: &str, kind: tar::EntryType, mode: u32, data: &[u8]| {
            let mut header = tar::Header::new_gnu();
            header.set_path(path).unwrap();
            header.set_entry_type(kind);
            header.set_mode(mode);
            header.set_size(data.len() as u64);
            header.set_cksum();
            tar.append(&header, data).unwrap();
        };
        add(&format!("{root}/"), tar::EntryType::Directory, 0o755, b"");
        add(
            &format!("{root}/winter-hub"),
            tar::EntryType::Regular,
            0o755,
            b"bin",
        );
        add(
            &format!("{root}/component.toml"),
            tar::EntryType::Regular,
            0o644,
            declaration.as_bytes(),
        );
        for (name, mode) in extra {
            add(
                &format!("{root}/{name}"),
                tar::EntryType::Regular,
                *mode,
                b"data",
            );
        }
        tar.into_inner().unwrap().finish().unwrap()
    }

    struct Source {
        bytes: Vec<u8>,
        calls: RefCell<u32>,
    }

    impl ReleaseSource for Source {
        fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
            *self.calls.borrow_mut() += 1;
            Ok(Sha256::digest(&self.bytes).into())
        }

        fn download(&self, _: &Release, into: &mut dyn Write) -> Result<String, SourceError> {
            *self.calls.borrow_mut() += 1;
            into.write_all(&self.bytes).unwrap();
            Ok("https://example.invalid/a".to_owned())
        }
    }

    fn release() -> Release {
        Release {
            role: Role::Hub,
            version: Version::parse("1.2.3").unwrap(),
            target: TARGET,
        }
    }

    fn install(
        home: &Path,
        failing: &Failing,
        source: &Source,
    ) -> Result<InstallOutcome, InstallError> {
        HostVersionCache::with_durability(&HostFiles, Limits::DEFAULT, Box::new(failing)).install(
            &release(),
            home,
            source,
        )
    }

    fn versions_dir(home: &Path) -> PathBuf {
        home.join("winter/versions/hub/1.2.3")
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .unwrap()
            .map(|item| item.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn source() -> Source {
        Source {
            bytes: archive(),
            calls: RefCell::new(0),
        }
    }

    // A separate test-binary invocation holds the real installer lock at the rename boundary.
    #[test]
    fn publication_interruption_child() {
        use std::os::unix::net::UnixStream;
        use std::time::Duration;

        let Some(home) = std::env::var_os("WINTER_PUBLICATION_CHILD_HOME") else {
            return;
        };
        struct Pause {
            socket: PathBuf,
            after: bool,
        }
        impl Durability for Pause {
            fn sync_dirs(&self, dir: &Path) -> io::Result<()> {
                HostDurability.sync_dirs(dir)
            }
            fn publish(&self, staged: &Path, entry: &Path) -> io::Result<()> {
                if self.after {
                    HostDurability.publish(staged, entry)?;
                }
                let mut stream = UnixStream::connect(&self.socket)?;
                stream.set_read_timeout(Some(Duration::from_secs(20)))?;
                stream.write_all(b"ready")?;
                let mut byte = [0];
                // The parent kills this process; timeout also bounds an orphan.
                let _ = stream.read(&mut byte);
                panic!("publication child was not interrupted");
            }
            fn sync_dir(&self, dir: &Path) -> io::Result<()> {
                HostDurability.sync_dir(dir)
            }
        }
        let pause = Pause {
            socket: PathBuf::from(std::env::var_os("WINTER_PUBLICATION_SOCKET").unwrap()),
            after: std::env::var_os("WINTER_PUBLICATION_AFTER").is_some(),
        };
        let cache = HostVersionCache::with_durability(&HostFiles, Limits::DEFAULT, Box::new(pause));
        cache
            .install(&release(), Path::new(&home), &source())
            .unwrap();
        panic!("publication child unexpectedly finished");
    }

    #[test]
    fn publication_interruption_recovers_on_retry() {
        use std::os::unix::fs::MetadataExt;
        use std::os::unix::net::UnixListener;
        use std::os::unix::process::ExitStatusExt;
        use std::process::Command;
        use std::time::Duration;

        struct ChildGuard(std::process::Child);
        impl Drop for ChildGuard {
            fn drop(&mut self) {
                if matches!(self.0.try_wait(), Ok(None) | Err(_)) {
                    let _ = self.0.kill();
                    let _ = self.0.wait();
                }
            }
        }
        fn complete(entry: &Path, release: &Release) {
            assert!(view::check_staged(entry, release).unwrap().is_ok());
            let table = fs::read_to_string(entry.join("component.toml"))
                .unwrap()
                .parse::<toml::Table>()
                .unwrap();
            assert!(validate(&table, "hub", "1.2.3", TARGET).is_ok());
            let executable = entry.join("winter-hub");
            assert_eq!(fs::read(&executable).unwrap(), b"bin");
            assert_ne!(
                fs::metadata(executable).unwrap().permissions().mode() & 0o100,
                0
            );
        }

        let _gate = crate::test_gate::spawning();
        for after in [false, true] {
            let home = tempfile::tempdir().unwrap();
            let socket = home.path().join("ready.sock");
            let listener = UnixListener::bind(&socket).unwrap();
            listener.set_nonblocking(true).unwrap();
            let mut command = Command::new(std::env::current_exe().unwrap());
            command
                .args([
                    "--exact",
                    "install::cache::tests::publication_interruption_child",
                ])
                .env_clear()
                .env("WINTER_PUBLICATION_CHILD_HOME", home.path())
                .env("WINTER_PUBLICATION_SOCKET", &socket);
            if after {
                command.env("WINTER_PUBLICATION_AFTER", "1");
            }
            let mut child = ChildGuard(command.spawn().unwrap());
            let deadline = Instant::now() + Duration::from_secs(10);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                        assert!(
                            child.0.try_wait().unwrap().is_none(),
                            "child exited before readiness"
                        );
                        assert!(Instant::now() < deadline, "child did not reach publication");
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(error) => panic!("readiness accept: {error}"),
                }
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut ready = [0; 5];
            stream.read_exact(&mut ready).unwrap();
            assert_eq!(&ready, b"ready");

            let release = release();
            let place = Place::new(&release, home.path());
            let staging: Vec<_> = listing(&place.root)
                .into_iter()
                .filter(|name| name.starts_with(&place.staging_prefix()))
                .collect();
            assert_eq!(staging.len(), 1);
            let staged = place.root.join(&staging[0]).join("entry");
            if after {
                assert!(!staged.exists());
                complete(&place.entry, &release);
            } else {
                assert!(!place.entry.exists());
                complete(&staged, &release);
            }
            let lock_file = OpenOptions::new().write(true).open(&place.lock).unwrap();
            let lock_inode = lock_file.metadata().unwrap().ino();
            assert!(!try_flock(&lock_file).unwrap());
            child.0.kill().unwrap();
            let status = child.0.wait().unwrap();
            assert_eq!(status.signal(), Some(libc::SIGKILL));
            if after {
                complete(&place.entry, &release);
            } else {
                assert!(!place.entry.exists());
                complete(&staged, &release);
            }

            // A fresh caller obtains the persistent target lock and reclaims the orphan.
            let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
            let lock = cache.take_lock(&place).unwrap();
            assert_eq!(lock.0.metadata().unwrap().ino(), lock_inode);
            sweep(&place, &lock.0).unwrap();
            assert!(!place.root.join(&staging[0]).exists());
            drop(lock);
            let before = after.then(|| {
                (
                    fs::metadata(place.entry.join("component.toml"))
                        .unwrap()
                        .ino(),
                    fs::metadata(place.entry.join("winter-hub")).unwrap().ino(),
                )
            });
            let retry = source();
            let outcome = cache.install(&release, home.path(), &retry).unwrap();
            if after {
                assert!(matches!(outcome, InstallOutcome::AlreadyPresent));
                assert_eq!(*retry.calls.borrow(), 0);
                assert_eq!(
                    before.unwrap(),
                    (
                        fs::metadata(place.entry.join("component.toml"))
                            .unwrap()
                            .ino(),
                        fs::metadata(place.entry.join("winter-hub")).unwrap().ino(),
                    )
                );
            } else {
                assert!(matches!(
                    outcome,
                    InstallOutcome::Fetched { sync_warning: None }
                ));
                assert_eq!(*retry.calls.borrow(), 2);
            }
            complete(&place.entry, &release);
            assert_eq!(fs::metadata(&place.lock).unwrap().ino(), lock_inode);
            let lock = cache.take_lock(&place).unwrap();
            drop(lock);
        }
    }

    #[test]
    fn install_sweeps_staging_through_linked_home() {
        use std::os::unix::fs::symlink;
        let _gate = leasing();
        let tree = tempfile::tempdir().unwrap();
        let real = tree.path().join("real");
        fs::create_dir(&real).unwrap();
        let linked = tree.path().join("linked");
        symlink(&real, &linked).unwrap();
        let staging = versions_dir(&real).join(format!(".staging-{TARGET}-7"));
        fs::create_dir_all(&staging).unwrap();
        let collision = versions_dir(&real).join(format!(
            ".staging-{TARGET}-{}{:020}",
            std::process::id(),
            NEXT_STAGING.load(Ordering::Relaxed)
        ));
        fs::create_dir(&collision).unwrap();
        let result = install(&linked, &Failing::default(), &source()).unwrap();
        assert!(matches!(result, InstallOutcome::Fetched { .. }));
        assert!(!staging.exists());
        assert!(!collision.exists());
    }

    #[test]
    fn generated_staging_is_reclaimed_by_normal_sweep() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let home_dir = home.path().canonicalize().unwrap();
        let release = release();
        let place = Place::new(&release, &home_dir);
        fs::create_dir_all(&place.root).unwrap();
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let lock = cache.take_lock(&place).unwrap();
        let staging = allocate_staging(&place).unwrap();
        fs::write(staging.join("leftover"), b"data").unwrap();
        sweep(&place, &lock.0).unwrap();
        assert!(!staging.exists());
    }

    #[test]
    fn sweep_reclaims_through_symlinked_home() {
        use std::os::unix::fs::symlink;
        let _gate = leasing();
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path().canonicalize().unwrap();
        let real = root.join("real");
        fs::create_dir(&real).unwrap();
        let linked = root.join("linked");
        symlink(&real, &linked).unwrap();
        let release = release();
        let linked_place = Place::new(&release, &linked);
        fs::create_dir_all(&linked_place.root).unwrap();
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let lock = cache.take_lock(&linked_place).unwrap();
        let staging = allocate_staging(&linked_place).unwrap();
        fs::write(staging.join("leftover"), b"data").unwrap();

        sweep(&linked_place, &lock.0).unwrap();
        assert!(!staging.exists());
    }

    #[test]
    fn retirement_during_the_first_judgement_is_rejudged_under_target_lock() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let root = versions_dir(home.path());
        fs::create_dir_all(root.join(TARGET)).unwrap();
        File::create(root.join(format!("{TARGET}.lock"))).unwrap();
        // The source is reached rather than an invalid-entry error being returned.
        struct Offline;
        impl ReleaseSource for Offline {
            fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
                Err(SourceError::Offline)
            }
            fn download(&self, _: &Release, _: &mut dyn Write) -> Result<String, SourceError> {
                unreachable!()
            }
        }
        let mut cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let entry = root.join(TARGET);
        // Retired once; the judgement under the lock finds no directory to open.
        cache.judging = Box::new(move || fs::remove_dir_all(&entry).unwrap());
        assert!(matches!(
            cache.install(&release(), home.path(), &Offline),
            Err(InstallError::Source {
                cause: SourceError::Offline,
                ..
            })
        ));
    }

    #[test]
    fn missing_manifest_remains_invalid_after_locked_rejudgement() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let root = versions_dir(home.path());
        fs::create_dir_all(root.join(TARGET)).unwrap();
        File::create(root.join(format!("{TARGET}.lock"))).unwrap();
        let source = source();
        assert!(matches!(
            install(home.path(), &Failing::default(), &source),
            Err(InstallError::InvalidEntry { .. })
        ));
        assert_eq!(*source.calls.borrow(), 0);
    }

    #[test]
    fn a_linked_lock_is_refused_without_following_it() {
        use std::os::unix::fs::symlink;
        let _gate = leasing();
        // An absent entry takes the lock to fetch; an invalid one reopens it to rejudge.
        for entry_present in [false, true] {
            for target_present in [false, true] {
                let home = tempfile::tempdir().unwrap();
                let root = versions_dir(home.path());
                fs::create_dir_all(&root).unwrap();
                if entry_present {
                    fs::create_dir(root.join(TARGET)).unwrap();
                }
                let outside = home.path().join("outside");
                // Held, so that following the link would time out instead.
                let held = target_present.then(|| {
                    let file = File::create(&outside).unwrap();
                    assert!(try_flock(&file).unwrap());
                    file
                });
                let lock = root.join(format!("{TARGET}.lock"));
                symlink(&outside, &lock).unwrap();
                let limits = Limits {
                    lock_wait: std::time::Duration::from_millis(50),
                    ..Limits::DEFAULT
                };
                let source = source();
                let result = HostVersionCache::new(&HostFiles, limits).install(
                    &release(),
                    home.path(),
                    &source,
                );
                assert!(
                    matches!(&result, Err(InstallError::Cache { path, .. }) if *path == lock),
                    "{result:?}"
                );
                // Only the checksum of an absent entry precedes the lock.
                assert_eq!(*source.calls.borrow(), u32::from(!entry_present));
                assert_eq!(outside.exists(), target_present);
                assert_eq!(root.join(TARGET).exists(), entry_present);
                drop(held);
            }
        }
    }

    #[test]
    fn a_staged_entry_the_shared_check_refuses_is_not_published() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        // The executable is there and runnable, but the manifest naming it is over the
        // size the entry check reads.
        let declaration = format!(
            "handoff = 1\nexecutable = \"{}winter-hub\"\n",
            "./".repeat(600_000)
        );
        let source = Source {
            bytes: archive_declaring(&declaration, &[]),
            calls: RefCell::new(0),
        };
        let failing = Failing::default();
        let result = install(home.path(), &failing, &source);
        assert!(
            matches!(&result, Err(InstallError::Unusable { reason, .. }) if reason.contains("larger than")),
            "{result:?}"
        );
        assert!(failing.steps.borrow().is_empty());
        assert_eq!(
            listing(&versions_dir(home.path())),
            [format!("{TARGET}.lock")]
        );
    }

    #[test]
    fn invalid_entry_rejudgement_rejects_nonregular_locks_without_blocking() {
        use std::ffi::CString;
        use std::os::unix::net::UnixListener;
        use std::process::Command;
        use std::time::Duration;

        const CHILD_HOME: &str = "WINTER_TEST_NONREGULAR_LOCK_HOME";
        if let Some(home) = std::env::var_os(CHILD_HOME) {
            let home = PathBuf::from(home);
            let lock = versions_dir(&home).join(format!("{TARGET}.lock"));
            let source = source();
            let result = install(&home, &Failing::default(), &source);
            assert!(matches!(result, Err(InstallError::Cache { path, .. }) if path == lock));
            assert_eq!(*source.calls.borrow(), 0);
            assert!(versions_dir(&home).join(TARGET).is_dir());
            return;
        }

        let _gate = crate::test_gate::spawning();
        for kind in ["fifo", "fifo-with-reader", "directory", "socket"] {
            let home = tempfile::tempdir().unwrap();
            let root = versions_dir(home.path());
            fs::create_dir_all(root.join(TARGET)).unwrap();
            let lock = root.join(format!("{TARGET}.lock"));
            let mut reader = None;
            let mut listener = None;
            match kind {
                "fifo" | "fifo-with-reader" => {
                    let path = CString::new(lock.as_os_str().as_bytes()).unwrap();
                    // SAFETY: path is a valid NUL-terminated pathname.
                    assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
                    if kind == "fifo-with-reader" {
                        reader = Some(
                            OpenOptions::new()
                                .read(true)
                                .custom_flags(libc::O_NONBLOCK)
                                .open(&lock)
                                .unwrap(),
                        );
                    }
                }
                "directory" => fs::create_dir(&lock).unwrap(),
                "socket" => listener = Some(UnixListener::bind(&lock).unwrap()),
                _ => unreachable!(),
            }
            struct ChildGuard(std::process::Child);
            impl Drop for ChildGuard {
                fn drop(&mut self) {
                    if matches!(self.0.try_wait(), Ok(None) | Err(_)) {
                        let _ = self.0.kill();
                        let _ = self.0.wait();
                    }
                }
            }
            let mut child = ChildGuard(Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "install::cache::tests::invalid_entry_rejudgement_rejects_nonregular_locks_without_blocking"])
                .env_clear()
                .env(CHILD_HOME, home.path())
                .spawn().unwrap());
            let deadline = Instant::now() + Duration::from_secs(5);
            let status = loop {
                if let Some(status) = child.0.try_wait().unwrap() {
                    break status;
                }
                if Instant::now() >= deadline {
                    panic!("{kind}: opening the lock blocked");
                }
                thread::sleep(Duration::from_millis(10));
            };
            assert!(status.success(), "{kind}: {status}");
            drop((reader, listener));
        }
    }

    #[test]
    fn invalid_entry_rejudgement_times_out_on_held_regular_lock() {
        use std::time::Duration;

        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let root = versions_dir(home.path());
        fs::create_dir_all(root.join(TARGET)).unwrap();
        let path = root.join(format!("{TARGET}.lock"));
        let held = File::create(&path).unwrap();
        assert!(try_flock(&held).unwrap());
        let limits = Limits {
            lock_wait: Duration::from_millis(50),
            lock_poll: Duration::from_millis(5),
            ..Limits::DEFAULT
        };
        let cache = HostVersionCache::new(&HostFiles, limits);
        let source = source();
        let started = Instant::now();
        let result = cache.install(&release(), home.path(), &source);
        assert!(matches!(result, Err(InstallError::LockTimeout { lock, .. }) if lock == path));
        assert!(started.elapsed() >= limits.lock_wait);
        assert_eq!(*source.calls.borrow(), 0);
        drop(held);
        assert!(matches!(
            cache.install(&release(), home.path(), &source),
            Err(InstallError::InvalidEntry { .. })
        ));
    }

    #[test]
    fn a_staged_sync_or_rename_failure_publishes_nothing_and_leaves_no_staging() {
        let _gate = leasing();
        for failing in [
            Failing {
                sync_dirs: true,
                ..Failing::default()
            },
            Failing {
                publish: true,
                ..Failing::default()
            },
        ] {
            let home = tempfile::tempdir().unwrap();
            let error = install(home.path(), &failing, &source()).unwrap_err();
            assert!(matches!(error, InstallError::Cache { .. }), "{error:?}");
            assert_eq!(
                listing(&versions_dir(home.path())),
                [format!("{TARGET}.lock")]
            );
            // Nothing past the failed step ran.
            assert!(!failing.steps.borrow().contains(&"sync_dir"));
        }
    }

    #[test]
    fn a_file_with_no_read_or_write_mode_still_installs() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let source = Source {
            bytes: archive_with(&[("write-only", 0o200), ("closed", 0o000)]),
            calls: RefCell::new(0),
        };
        let outcome = install(home.path(), &Failing::default(), &source).unwrap();
        assert!(matches!(outcome, InstallOutcome::Fetched { .. }));
        let entry = versions_dir(home.path()).join(TARGET);
        let mode =
            |name: &str| fs::metadata(entry.join(name)).unwrap().permissions().mode() & 0o777;
        assert_eq!((mode("write-only"), mode("closed")), (0o200, 0o000));
    }

    #[test]
    fn a_parent_sync_failure_commits_with_a_warning_and_a_retry_is_present() {
        let _gate = leasing();
        let home = tempfile::tempdir().unwrap();
        let failing = Failing {
            sync_dir: true,
            ..Failing::default()
        };
        let first = source();
        let outcome = install(home.path(), &failing, &first).unwrap();
        let InstallOutcome::Fetched { sync_warning } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(sync_warning.unwrap().to_string(), "parent sync failed");
        let manifest = fs::read_to_string(
            versions_dir(home.path())
                .join(TARGET)
                .join("component.toml"),
        )
        .unwrap();
        let table = manifest.parse::<toml::Table>().unwrap();
        assert!(crate::dispatch::validate(&table, "hub", "1.2.3", TARGET).is_ok());
        assert_eq!(
            listing(&versions_dir(home.path())),
            [TARGET.to_owned(), format!("{TARGET}.lock")]
        );

        let retry = source();
        let outcome = install(home.path(), &Failing::default(), &retry).unwrap();
        assert!(matches!(outcome, InstallOutcome::AlreadyPresent));
        assert_eq!(*retry.calls.borrow(), 0);
    }

    fn header(kind: tar::EntryType, path: &[u8]) -> tar::Header {
        let mut header = tar::Header::new_gnu();
        // Raw names admit absolute paths and parent components, which `set_path` refuses.
        header.as_mut_bytes()[..path.len()].copy_from_slice(path);
        header.set_entry_type(kind);
        header.set_cksum();
        header
    }

    fn admitted(kind: tar::EntryType, path: &str) -> Result<Admission, String> {
        let header = header(kind, path.as_bytes());
        admit(header.entry_type(), &header.path_bytes(), "winter-hub-t")
    }

    #[test]
    fn confinement_admits_only_files_and_directories_under_the_one_top_level_directory() {
        use tar::EntryType as T;
        let file = |relative: &str| Admission {
            kind: Admitted::File,
            relative: relative.into(),
        };
        assert_eq!(
            admitted(T::Directory, "winter-hub-t/").unwrap(),
            Admission {
                kind: Admitted::Directory,
                relative: PathBuf::new()
            }
        );
        assert_eq!(
            admitted(T::Regular, "winter-hub-t/a/b").unwrap(),
            file("a/b")
        );
        assert_eq!(admitted(T::Regular, "winter-hub-t/./a").unwrap(), file("a"));
        for (kind, path) in [
            (T::Regular, "/winter-hub-t/a"),
            (T::Regular, "/outside"),
            (T::Regular, "winter-hub-t/../outside"),
            (T::Regular, "winter-hub-t/a/../../outside"),
            (T::Regular, "other/a"),
            (T::Regular, "winter-hub-t-other/a"),
            (T::Regular, "winter-hub-t"),
            (T::Symlink, "winter-hub-t/link"),
            (T::Link, "winter-hub-t/link"),
            (T::Char, "winter-hub-t/device"),
            (T::Block, "winter-hub-t/device"),
            (T::Fifo, "winter-hub-t/fifo"),
        ] {
            assert!(admitted(kind, path).is_err(), "{kind:?} {path}");
        }
    }

    #[test]
    fn modes_lose_setuid_setgid_sticky_and_group_and_world_write() {
        for (mode, expected) in [
            (0o7777, 0o755),
            (0o4755, 0o755),
            (0o2755, 0o755),
            (0o1755, 0o755),
            (0o666, 0o644),
            (0o775, 0o755),
            (0o700, 0o700),
            (0o655, 0o655 & 0o755),
            (0o644, 0o644),
        ] {
            assert_eq!(masked(mode), expected, "{mode:o}");
        }
    }

    #[test]
    fn a_manifest_value_round_trips_through_toml() {
        for text in ["winter-hub", "a\"b\\c", "tab\t\u{7f}é"] {
            let value = toml::Value::String(text.to_owned());
            let written =
                manifest_text("hub", "1.2.3", TARGET, &toml::Value::Integer(1), &value).unwrap();
            let table = written.parse::<toml::Table>().unwrap();
            assert_eq!(table["executable"], value);
            assert_eq!(table["handoff"].as_integer(), Some(1));
        }
    }
}
