//! Ownership of the legacy CLI's Python environment: where it physically is, the lease that
//! guards it and the stamp that records which source it was synchronized for.
//!
//! The lease is a `flock(2)` lock on a stable sibling of the venv, so it survives the venv
//! being replaced and, as an open-file-description lock, survives `execve`. Conversions are
//! not assumed atomic: every change of mode releases, reacquires and observes freshness again.
//!
//! States, each consumed by the operation that leaves it:
//!
//! ```text
//! Unlocked -shared-> Warm  (into_fd: the descriptor to keep across exec)
//!                 -> Stale -release-> Upgrading -exclusive-> Exclusive
//! Exclusive -invalidate-> Invalidated -publish-> Exclusive
//! Exclusive -release-> Downgrading -shared-> Warm, or Busy when changed while unlocked
//! ```

use std::collections::VecDeque;
use std::ffi::{OsStr, OsString};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::SystemTime;

use super::LegacyError;

const VENV_VARIABLE: &str = "UV_PROJECT_ENVIRONMENT";
const LEASE_SUFFIX: &str = ".winter-launch.lock";
const STAMP_NAME: &str = ".winter-sync-stamp";
const STAMP_HEADER: &[u8] = b"winter-sync-v1\n";
const ENTRYPOINT: &str = "bin/winter";
const DEPENDENCY_INPUTS: [&str; 3] = ["uv.lock", "pyproject.toml", ".python-version"];
/// The symlinks followed in one destination before it is treated as a loop.
const MAX_LINKS: usize = 40;

fn setup(path: &Path, source: io::Error) -> LegacyError {
    LegacyError::Setup {
        path: path.to_path_buf(),
        source,
    }
}

/// The exact stamp bytes for a source identity.
fn encode_stamp(source_id: &[u8]) -> Vec<u8> {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut stamp = STAMP_HEADER.to_vec();
    for byte in source_id {
        stamp.push(DIGITS[usize::from(byte >> 4)]);
        stamp.push(DIGITS[usize::from(byte & 0xf)]);
    }
    stamp.push(b'\n');
    stamp
}

/// The source identity a stamp records; `None` for any other format.
fn decode_stamp(stamp: &[u8]) -> Option<Vec<u8>> {
    fn nibble(digit: u8) -> Option<u8> {
        match digit {
            b'0'..=b'9' => Some(digit - b'0'),
            b'a'..=b'f' => Some(digit - b'a' + 10),
            _ => None,
        }
    }
    let hex = stamp.strip_prefix(STAMP_HEADER)?.strip_suffix(b"\n")?;
    let (pairs, rest) = hex.as_chunks::<2>();
    if !rest.is_empty() {
        return None;
    }
    pairs
        .iter()
        .map(|&[high, low]| Some(nibble(high)? << 4 | nibble(low)?))
        .collect()
}

/// A stamp as found on disk.
#[derive(Debug)]
struct Stamp {
    bytes: Vec<u8>,
    modified: SystemTime,
}

/// What freshness is decided from.
#[derive(Debug)]
struct Facts {
    entrypoint_executable: bool,
    stamp: Option<Stamp>,
    /// Modification times of the dependency inputs that exist.
    inputs: Vec<SystemTime>,
    source_id: Vec<u8>,
}

/// Whether the venv can run the selected source as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Freshness {
    Warm,
    Stale,
}

/// Whether the stamp records this source and no dependency input is newer than it.
fn stamp_current(facts: &Facts) -> bool {
    facts.stamp.as_ref().is_some_and(|stamp| {
        decode_stamp(&stamp.bytes).is_some_and(|recorded| recorded == facts.source_id)
            && facts.inputs.iter().all(|input| *input <= stamp.modified)
    })
}

fn freshness(facts: &Facts) -> Freshness {
    if facts.entrypoint_executable && stamp_current(facts) {
        Freshness::Warm
    } else {
        Freshness::Stale
    }
}

/// The physical venv for one selected source, and its lease file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Destination {
    /// The canonical selected-cli directory, whose native bytes identify the source.
    selected_cli: PathBuf,
    pub(super) venv: PathBuf,
    pub(super) lease_file: PathBuf,
}

impl Destination {
    /// Resolves the venv for the canonical `selected_cli` from the inherited environment.
    pub(super) fn resolve(
        selected_cli: &Path,
        inherited: &[(OsString, OsString)],
    ) -> Result<Self, LegacyError> {
        let requested = inherited
            .iter()
            .find(|(key, _)| key == VENV_VARIABLE)
            .map(|(_, value)| value.as_os_str())
            .filter(|value| !value.is_empty())
            .unwrap_or(OsStr::new(".venv"));
        let venv = physical(&selected_cli.join(requested))?;
        let mut lease_file = venv.clone().into_os_string().into_vec();
        lease_file.extend_from_slice(LEASE_SUFFIX.as_bytes());
        Ok(Self {
            selected_cli: selected_cli.to_path_buf(),
            venv,
            lease_file: PathBuf::from(OsString::from_vec(lease_file)),
        })
    }

    /// Creates the lease file and its parent directories as needed, without taking a lock.
    pub(super) fn open(self) -> Result<Unlocked, LegacyError> {
        if let Some(parent) = self.lease_file.parent() {
            fs::create_dir_all(parent).map_err(|error| setup(parent, error))?;
        }
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(&self.lease_file)
            .and_then(|file| above_standard_streams(file.into()))
            .map_err(|error| setup(&self.lease_file, error))?;
        Ok(Unlocked(Handle {
            destination: self,
            fd: file,
        }))
    }

    pub(super) fn entrypoint(&self) -> PathBuf {
        self.venv.join(ENTRYPOINT)
    }

    fn stamp(&self) -> PathBuf {
        self.venv.join(STAMP_NAME)
    }

    fn source_id(&self) -> &[u8] {
        self.selected_cli.as_os_str().as_bytes()
    }

    fn observe(&self) -> Result<Facts, LegacyError> {
        let entrypoint = self.entrypoint();
        let entrypoint_executable = found(&entrypoint, fs::metadata(&entrypoint))?
            .is_some_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0);
        let stamp_path = self.stamp();
        let stamp = found(&stamp_path, read_stamp(&stamp_path))?;
        let mut inputs = Vec::new();
        for name in DEPENDENCY_INPUTS {
            let input = self.selected_cli.join(name);
            let modified = fs::metadata(&input).and_then(|meta| meta.modified());
            inputs.extend(found(&input, modified)?);
        }
        Ok(Facts {
            entrypoint_executable,
            stamp,
            inputs,
            source_id: self.source_id().to_vec(),
        })
    }
}

/// Separates absence from failure: only not-found means there is nothing there.
fn found<T>(path: &Path, result: io::Result<T>) -> Result<Option<T>, LegacyError> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(setup(path, error)),
    }
}

/// Reads the bytes and modification time from one open file, so both describe the same stamp.
fn read_stamp(path: &Path) -> io::Result<Stamp> {
    let mut file = File::open(path)?;
    let modified = file.metadata()?.modified()?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    Ok(Stamp { bytes, modified })
}

/// The absolute `path` with every symlink followed as far as the filesystem goes and the
/// missing remainder appended. A dangling link is followed too, so the result does not change
/// when its target is created.
fn physical(path: &Path) -> Result<PathBuf, LegacyError> {
    fn parts(path: &Path) -> impl DoubleEndedIterator<Item = OsString> {
        path.components()
            .map(|part| part.as_os_str().to_os_string())
    }
    let mut pending: VecDeque<OsString> = parts(path).collect();
    let mut resolved = PathBuf::new();
    let mut missing = false;
    let mut links = 0;
    while let Some(part) = pending.pop_front() {
        match Path::new(&part).components().next() {
            Some(Component::RootDir) => resolved = PathBuf::from("/"),
            Some(Component::ParentDir) => {
                if missing {
                    let reason = "'..' cannot follow a directory that does not exist";
                    let error = io::Error::new(io::ErrorKind::InvalidInput, reason);
                    return Err(setup(path, error));
                }
                let meta = fs::metadata(&resolved).map_err(|error| setup(&resolved, error))?;
                if !meta.is_dir() {
                    return Err(setup(&resolved, io::ErrorKind::NotADirectory.into()));
                }
                resolved.pop();
            }
            Some(Component::Normal(name)) => {
                let next = resolved.join(name);
                if missing {
                    resolved = next;
                    continue;
                }
                match found(&next, fs::symlink_metadata(&next))? {
                    None => {
                        missing = true;
                        resolved = next;
                    }
                    Some(meta) if meta.is_symlink() => {
                        links += 1;
                        if links > MAX_LINKS {
                            let error = io::Error::from_raw_os_error(libc::ELOOP);
                            return Err(setup(&next, error));
                        }
                        let target = fs::read_link(&next).map_err(|error| setup(&next, error))?;
                        for part in parts(&target).rev() {
                            pending.push_front(part);
                        }
                    }
                    Some(_) => resolved = next,
                }
            }
            Some(Component::CurDir | Component::Prefix(_)) | None => {}
        }
    }
    Ok(resolved)
}

/// Moves a close-on-exec descriptor that landed on a standard stream above them, leaving that
/// stream closed as it was.
fn above_standard_streams(fd: OwnedFd) -> io::Result<OwnedFd> {
    if fd.as_raw_fd() > libc::STDERR_FILENO {
        return Ok(fd);
    }
    // SAFETY: duplicating a descriptor takes no pointers, and `fd` is open and owned here.
    let moved = unsafe {
        libc::fcntl(
            fd.as_raw_fd(),
            libc::F_DUPFD_CLOEXEC,
            libc::STDERR_FILENO + 1,
        )
    };
    if moved == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `moved` is a new descriptor that nothing else owns.
    Ok(unsafe { OwnedFd::from_raw_fd(moved) })
}

/// The open lease file. Dropping it closes the descriptor, which releases any lock.
#[derive(Debug)]
struct Handle {
    destination: Destination,
    fd: OwnedFd,
}

impl Handle {
    fn flock(&self, operation: libc::c_int) -> io::Result<()> {
        // SAFETY: flock takes no pointers, and the descriptor is open and owned by `self`.
        if unsafe { libc::flock(self.fd.as_raw_fd(), operation) } == -1 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Takes a lock without waiting, then observes the venv under it.
    fn lock(&self, mode: libc::c_int) -> Result<Facts, LegacyError> {
        self.flock(mode | libc::LOCK_NB).map_err(|error| {
            if error.raw_os_error() == Some(libc::EWOULDBLOCK) {
                self.busy()
            } else {
                setup(&self.destination.lease_file, error)
            }
        })?;
        self.destination.observe()
    }

    fn unlock(&self) -> Result<(), LegacyError> {
        self.flock(libc::LOCK_UN)
            .map_err(|error| setup(&self.destination.lease_file, error))
    }

    fn busy(&self) -> LegacyError {
        LegacyError::Busy {
            venv: self.destination.venv.clone(),
        }
    }
}

/// An open lease file that has not been locked yet.
#[derive(Debug)]
pub(super) struct Unlocked(Handle);

/// A shared lease, typed by what was observed under it.
#[derive(Debug)]
pub(super) enum Shared {
    Warm(Warm),
    Stale(Stale),
}

/// A shared lease on a venv to hand over: warm when it was taken, or unchanged since the
/// exclusive holder left it.
#[derive(Debug)]
pub(super) struct Warm(Handle);

/// A shared lease on a venv that needs synchronization.
#[derive(Debug)]
pub(super) struct Stale(Handle);

/// Released from shared, on the way to exclusive.
#[derive(Debug)]
pub(super) struct Upgrading(Handle);

/// The exclusive lease.
#[derive(Debug)]
pub(super) struct Exclusive(Handle);

/// The exclusive lease with no success stamp left: the only state in which to synchronize.
/// Dropping it, as on a failed synchronization, releases the lease and leaves the venv stale.
#[derive(Debug)]
pub(super) struct Invalidated(Handle);

/// Released from exclusive, on the way back to shared.
#[derive(Debug)]
pub(super) struct Downgrading {
    handle: Handle,
    /// Whether the entry point could run when the exclusive lease was let go.
    entrypoint_executable: bool,
}

impl Unlocked {
    pub(super) fn shared(self) -> Result<Shared, LegacyError> {
        Ok(match freshness(&self.0.lock(libc::LOCK_SH)?) {
            Freshness::Warm => Shared::Warm(Warm(self.0)),
            Freshness::Stale => Shared::Stale(Stale(self.0)),
        })
    }
}

impl Warm {
    /// The descriptor still holding the shared lease, for `ExecRequest::inherited_fds`.
    pub(super) fn into_fd(self) -> OwnedFd {
        self.0.fd
    }
}

impl Stale {
    pub(super) fn release(self) -> Result<Upgrading, LegacyError> {
        self.0.unlock()?;
        Ok(Upgrading(self.0))
    }
}

impl Upgrading {
    /// A warm result means another holder synchronized this source in the meantime.
    pub(super) fn exclusive(self) -> Result<(Exclusive, Freshness), LegacyError> {
        let observed = freshness(&self.0.lock(libc::LOCK_EX)?);
        Ok((Exclusive(self.0), observed))
    }
}

impl Exclusive {
    /// The lease descriptor's number, for tests of what a child inherits.
    #[cfg(test)]
    pub(super) fn raw_fd(&self) -> std::os::fd::RawFd {
        self.0.fd.as_raw_fd()
    }

    /// Removes the success stamp, which must precede any change to the venv.
    pub(super) fn invalidate(self) -> Result<Invalidated, LegacyError> {
        let stamp = self.0.destination.stamp();
        found(&stamp, fs::remove_file(&stamp))?;
        Ok(Invalidated(self.0))
    }

    pub(super) fn release(self) -> Result<Downgrading, LegacyError> {
        let entrypoint_executable = self.0.destination.observe()?.entrypoint_executable;
        self.0.unlock()?;
        Ok(Downgrading {
            handle: self.0,
            entrypoint_executable,
        })
    }
}

impl Invalidated {
    /// Records a successful synchronization. The new stamp's modification time is the time of
    /// this call, and a failure leaves neither a stamp nor a temporary file.
    pub(super) fn publish(self) -> Result<Exclusive, LegacyError> {
        let destination = &self.0.destination;
        let (temporary, mut file) = temporary_stamp(&destination.venv)?;
        let stamp = destination.stamp();
        let published = file
            .write_all(&encode_stamp(destination.source_id()))
            .map_err(|error| setup(&temporary, error))
            .and_then(|()| fs::rename(&temporary, &stamp).map_err(|error| setup(&stamp, error)));
        if let Err(error) = published {
            // The publication failure is the one to report.
            let _ = fs::remove_file(&temporary);
            return Err(error);
        }
        Ok(Exclusive(self.0))
    }
}

/// Creates a uniquely named file beside the stamp.
fn temporary_stamp(venv: &Path) -> Result<(PathBuf, File), LegacyError> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    loop {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let path = venv.join(format!("{STAMP_NAME}.{}.{sequence}", std::process::id()));
        match OpenOptions::new().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            // Left behind by an earlier process with this process id.
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(setup(&path, error)),
        }
    }
}

impl Downgrading {
    /// A stamp that is no longer current, or an entry point that appeared or disappeared,
    /// means the venv changed while unlocked, which is `Busy`. An entry point the
    /// synchronization never installed is no change: executing it reports it as missing.
    pub(super) fn shared(self) -> Result<Warm, LegacyError> {
        let observed = self.handle.lock(libc::LOCK_SH)?;
        if stamp_current(&observed) && observed.entrypoint_executable == self.entrypoint_executable
        {
            Ok(Warm(self.handle))
        } else {
            Err(self.handle.busy())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::fd::RawFd;
    use std::os::unix::fs::{MetadataExt, symlink};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant, UNIX_EPOCH};

    use tempfile::TempDir;

    use super::*;

    const INPUT_TIME: u64 = 1_000;
    const STAMP_TIME: u64 = 2_000;
    const LATER: u64 = 3_000;

    fn at(seconds: u64) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(seconds)
    }

    fn set_modified(path: &Path, seconds: u64) {
        let file = OpenOptions::new().write(true).open(path).unwrap();
        file.set_modified(at(seconds)).unwrap();
    }

    fn write_at(path: &Path, bytes: &[u8], seconds: u64) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, bytes).unwrap();
        set_modified(path, seconds);
    }

    fn environment(value: impl Into<OsString>) -> Vec<(OsString, OsString)> {
        vec![(VENV_VARIABLE.into(), value.into())]
    }

    /// A canonical temporary tree holding one selected-cli directory.
    struct Tree {
        _temp: TempDir,
        root: PathBuf,
        cli: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path().canonicalize().unwrap();
            let cli = root.join("source/tools/winter-cli");
            fs::create_dir_all(&cli).unwrap();
            Self {
                _temp: temp,
                root,
                cli,
            }
        }

        fn destination(&self) -> Destination {
            Destination::resolve(&self.cli, &[]).unwrap()
        }

        fn resolve(&self, value: impl Into<OsString>) -> Result<Destination, LegacyError> {
            Destination::resolve(&self.cli, &environment(value))
        }

        /// A tree whose default venv is synchronized for its selected-cli.
        fn warm() -> Self {
            let tree = Self::new();
            make_warm(&tree.destination());
            tree
        }
    }

    fn make_warm(destination: &Destination) {
        for name in DEPENDENCY_INPUTS {
            write_at(&destination.selected_cli.join(name), b"input", INPUT_TIME);
        }
        let entrypoint = destination.entrypoint();
        write_at(&entrypoint, b"#!/bin/sh\n", INPUT_TIME);
        fs::set_permissions(&entrypoint, Permissions::from_mode(0o755)).unwrap();
        let stamp = encode_stamp(destination.source_id());
        write_at(&destination.stamp(), &stamp, STAMP_TIME);
    }

    fn observed(destination: &Destination) -> Freshness {
        freshness(&destination.observe().unwrap())
    }

    fn unlocked(destination: &Destination) -> Unlocked {
        destination.clone().open().unwrap()
    }

    fn warm_lease(destination: &Destination) -> Warm {
        match unlocked(destination).shared().unwrap() {
            Shared::Warm(lease) => lease,
            Shared::Stale(_) => panic!("expected a warm venv"),
        }
    }

    fn stale_lease(destination: &Destination) -> Stale {
        match unlocked(destination).shared().unwrap() {
            Shared::Stale(lease) => lease,
            Shared::Warm(_) => panic!("expected a stale venv"),
        }
    }

    fn exclusive_lease(destination: &Destination) -> Exclusive {
        let upgrading = Upgrading(unlocked(destination).0);
        upgrading.exclusive().unwrap().0
    }

    #[track_caller]
    fn assert_busy<T: std::fmt::Debug>(result: Result<T, LegacyError>, destination: &Destination) {
        match result {
            Err(LegacyError::Busy { venv }) => assert_eq!(venv, destination.venv),
            other => panic!("expected Busy, got {other:?}"),
        }
    }

    #[track_caller]
    fn assert_setup<T: std::fmt::Debug>(result: Result<T, LegacyError>, expected: &Path) {
        match result {
            Err(LegacyError::Setup { path, .. }) => assert_eq!(path, expected),
            other => panic!("expected Setup, got {other:?}"),
        }
    }

    fn names(directory: &Path) -> Vec<OsString> {
        let mut names: Vec<_> = fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn stamp_bytes_are_exact_and_round_trip_native_bytes() {
        let source = b"/s \xff\x00\x0a";
        let stamp = encode_stamp(source);
        assert_eq!(stamp, b"winter-sync-v1\n2f7320ff000a\n");
        assert_eq!(decode_stamp(&stamp).unwrap(), source);
    }

    #[test]
    fn only_the_exact_stamp_format_decodes() {
        let malformed: [&[u8]; 10] = [
            b"",
            b"\n",
            b"winter-sync-v1\n",
            b"winter-sync-v1\n2f",
            b"winter-sync-v1\n2f\n\n",
            b"winter-sync-v1\n2F\n",
            b"winter-sync-v1\n2\n",
            b"winter-sync-v1\nzz\n",
            b"winter-sync-v0\n2f\n",
            b"winter-sync-v1\r\n2f\r\n",
        ];
        for bytes in malformed {
            assert_eq!(decode_stamp(bytes), None, "{bytes:?}");
        }
    }

    fn facts() -> Facts {
        let source_id = b"/source/\xff".to_vec();
        Facts {
            entrypoint_executable: true,
            stamp: Some(Stamp {
                bytes: encode_stamp(&source_id),
                modified: at(STAMP_TIME),
            }),
            inputs: vec![at(INPUT_TIME), at(STAMP_TIME)],
            source_id,
        }
    }

    #[test]
    fn unchanged_facts_are_warm_with_or_without_inputs() {
        assert_eq!(freshness(&facts()), Freshness::Warm);
        let mut none = facts();
        none.inputs.clear();
        assert_eq!(freshness(&none), Freshness::Warm);
    }

    #[test]
    fn each_changed_fact_is_stale() {
        let mut entrypoint = facts();
        entrypoint.entrypoint_executable = false;
        let mut absent = facts();
        absent.stamp = None;
        let mut changed = vec![entrypoint, absent];
        // Empty is the stamp the Bash launcher wrote.
        for bytes in [&b""[..], b"junk", b"winter-sync-v0\n2f\n"] {
            let mut stamp = facts();
            stamp.stamp.as_mut().unwrap().bytes = bytes.to_vec();
            changed.push(stamp);
        }
        let mut source = facts();
        source.source_id = b"/source/\xfe".to_vec();
        changed.push(source);
        for index in 0..facts().inputs.len() {
            let mut newer = facts();
            newer.inputs[index] = at(STAMP_TIME) + Duration::from_nanos(1);
            changed.push(newer);
        }
        for facts in changed {
            assert_eq!(freshness(&facts), Freshness::Stale, "{facts:?}");
        }
    }

    #[test]
    fn observation_reads_entrypoint_stamp_and_every_input() {
        let tree = Tree::warm();
        let destination = tree.destination();
        assert_eq!(observed(&destination), Freshness::Warm);
        for name in DEPENDENCY_INPUTS {
            let input = tree.cli.join(name);
            set_modified(&input, LATER);
            assert_eq!(observed(&destination), Freshness::Stale, "{name}");
            fs::remove_file(&input).unwrap();
            assert_eq!(observed(&destination), Freshness::Warm, "{name}");
        }
        let entrypoint = destination.entrypoint();
        fs::set_permissions(&entrypoint, Permissions::from_mode(0o644)).unwrap();
        assert_eq!(observed(&destination), Freshness::Stale);
        fs::remove_file(&entrypoint).unwrap();
        assert_eq!(observed(&destination), Freshness::Stale);
        fs::create_dir(&entrypoint).unwrap();
        assert_eq!(observed(&destination), Freshness::Stale);
        make_warm_again(&destination);
        fs::remove_file(destination.stamp()).unwrap();
        assert_eq!(observed(&destination), Freshness::Stale);
    }

    fn make_warm_again(destination: &Destination) {
        fs::remove_dir(destination.entrypoint()).unwrap();
        make_warm(destination);
        assert_eq!(observed(destination), Freshness::Warm);
    }

    #[test]
    fn switching_sources_and_back_requires_a_refresh_each_time() {
        let _gate = super::super::test_gate::leasing();
        let a = Tree::warm();
        let b_cli = a.root.join("other/tools/winter-cli");
        write_at(&b_cli.join("uv.lock"), b"input", INPUT_TIME);
        let shared = environment(a.root.join("shared-venv"));
        let for_a = Destination::resolve(&a.cli, &shared).unwrap();
        let for_b = Destination::resolve(&b_cli, &shared).unwrap();
        assert_eq!(for_a.lease_file, for_b.lease_file);
        make_warm(&for_a);

        let publish = |destination: &Destination| {
            let invalidated = exclusive_lease(destination).invalidate().unwrap();
            invalidated.publish().unwrap().release().unwrap();
        };
        assert_eq!(observed(&for_b), Freshness::Stale);
        publish(&for_b);
        // A's inputs are older than the stamp B published.
        assert_eq!(observed(&for_a), Freshness::Stale);
        publish(&for_a);
        assert_eq!(observed(&for_a), Freshness::Warm);
        assert_eq!(observed(&for_b), Freshness::Stale);
    }

    #[test]
    fn observation_failures_are_setup_errors() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        fs::remove_file(destination.stamp()).unwrap();
        fs::create_dir(destination.stamp()).unwrap();
        assert_setup(unlocked(&destination).shared(), &destination.stamp());

        // A file where a directory belongs is a failure rather than an absence.
        let file_venv = tree.resolve(tree.root.join("file-venv")).unwrap();
        fs::write(&file_venv.venv, b"").unwrap();
        assert_setup(unlocked(&file_venv).shared(), &file_venv.entrypoint());

        let looped = Tree::warm();
        let input = looped.cli.join("uv.lock");
        fs::remove_file(&input).unwrap();
        symlink("uv.lock", &input).unwrap();
        assert_setup(looped.destination().observe(), &input);
    }

    #[test]
    fn destinations_resolve_against_the_selected_cli() {
        let tree = Tree::new();
        let default = tree.cli.join(".venv");
        assert_eq!(tree.destination().venv, default);
        assert_eq!(tree.resolve("").unwrap().venv, default);
        assert_eq!(
            tree.destination().lease_file,
            tree.cli.join(".venv.winter-launch.lock")
        );

        let relocated = tree.root.join("not/yet/venv");
        let destination = tree.resolve(&relocated).unwrap();
        assert_eq!(destination.venv, relocated);
        assert_eq!(
            destination.lease_file,
            tree.root.join("not/yet/venv.winter-launch.lock")
        );

        assert_eq!(
            tree.resolve("../relative/./venv/").unwrap().venv,
            tree.root.join("source/tools/relative/venv")
        );
    }

    #[test]
    fn only_the_venv_variable_selects_the_destination() {
        let tree = Tree::new();
        let entry = |key: &str, name: &str| -> (OsString, OsString) {
            (key.into(), tree.root.join(name).into())
        };
        let mut inherited = vec![
            entry("HOME", "home"),
            entry("UV_PROJECT_ENVIRONMENT_OLD", "old"),
        ];
        let resolve = |inherited: &[(OsString, OsString)]| {
            Destination::resolve(&tree.cli, inherited).unwrap().venv
        };
        assert_eq!(resolve(&inherited), tree.cli.join(".venv"));
        inherited.push(entry(VENV_VARIABLE, "selected"));
        assert_eq!(resolve(&inherited), tree.root.join("selected"));
    }

    #[test]
    fn symlink_aliases_share_one_physical_lease() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::new();
        fs::create_dir(tree.root.join("real")).unwrap();
        symlink(tree.root.join("real"), tree.root.join("alias")).unwrap();
        symlink("../real", tree.root.join("source/relative-alias")).unwrap();
        let direct = tree.resolve(tree.root.join("real/new/venv")).unwrap();
        assert_eq!(direct.venv, tree.root.join("real/new/venv"));
        let aliases = [
            tree.root.join("alias/new/venv"),
            tree.root.join("source/relative-alias/new/venv"),
            tree.root.join("alias/../real/new/venv"),
        ];
        for alias in &aliases {
            assert_eq!(tree.resolve(alias).unwrap(), direct, "{alias:?}");
        }
        let _held = exclusive_lease(&direct);
        let alias = tree.resolve(&aliases[0]).unwrap();
        assert_busy(unlocked(&alias).shared(), &alias);
    }

    #[test]
    fn a_dangling_link_resolves_the_same_before_and_after_its_target_exists() {
        let tree = Tree::new();
        symlink("../../../target/venv", tree.cli.join(".venv")).unwrap();
        let before = tree.destination();
        assert_eq!(before.venv, tree.root.join("target/venv"));
        fs::create_dir_all(&before.venv).unwrap();
        assert_eq!(tree.destination(), before);
    }

    #[test]
    fn unresolvable_destinations_are_setup_errors() {
        let tree = Tree::new();
        let parent = tree.root.join("absent/../venv");
        match tree.resolve(&parent) {
            Err(LegacyError::Setup { path, source }) => {
                assert_eq!(path, parent);
                assert_eq!(source.kind(), io::ErrorKind::InvalidInput);
            }
            other => panic!("expected Setup, got {other:?}"),
        }
        symlink("loop", tree.root.join("loop")).unwrap();
        assert_setup(
            tree.resolve(tree.root.join("loop/venv")),
            &tree.root.join("loop"),
        );
        let file = tree.root.join("file");
        fs::write(&file, b"").unwrap();
        assert_setup(tree.resolve(file.join("..")), &file);
        assert_setup(tree.resolve(file.join("venv")), &file.join("venv"));
    }

    #[test]
    fn opening_creates_parents_and_never_truncates_or_unlinks_the_lease_file() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::new();
        let destination = tree.resolve(tree.root.join("a/b/venv")).unwrap();
        drop(unlocked(&destination));
        assert!(destination.lease_file.is_file());
        assert!(!destination.venv.exists());
        fs::write(&destination.lease_file, b"kept").unwrap();
        let inode = fs::metadata(&destination.lease_file).unwrap().ino();
        drop(exclusive_lease(&destination));
        assert_eq!(fs::read(&destination.lease_file).unwrap(), b"kept");
        assert_eq!(fs::metadata(&destination.lease_file).unwrap().ino(), inode);
    }

    #[test]
    fn lease_open_failures_are_setup_errors() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::new();
        let destination = tree.destination();
        fs::create_dir(&destination.lease_file).unwrap();
        assert_setup(destination.clone().open(), &destination.lease_file);

        let blocker = tree.root.join("blocker");
        fs::write(&blocker, b"").unwrap();
        let blocked = Destination {
            lease_file: blocker.join("venv.winter-launch.lock"),
            ..destination
        };
        assert_setup(blocked.open(), &blocker);
    }

    #[test]
    fn warm_readers_coexist_and_exclude_a_writer_without_changing_anything() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        let stamp = fs::read(destination.stamp()).unwrap();
        let contents = names(&destination.venv);
        let _first = warm_lease(&destination);
        let _second = warm_lease(&destination);
        assert_busy(
            Upgrading(unlocked(&destination).0).exclusive(),
            &destination,
        );
        assert_eq!(fs::read(destination.stamp()).unwrap(), stamp);
        assert_eq!(
            fs::metadata(destination.stamp())
                .unwrap()
                .modified()
                .unwrap(),
            at(STAMP_TIME)
        );
        assert_eq!(names(&destination.venv), contents);
    }

    #[test]
    fn a_writer_excludes_readers_and_writers_until_it_lets_go() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        let writer = exclusive_lease(&destination);
        assert_busy(unlocked(&destination).shared(), &destination);
        assert_busy(
            Upgrading(unlocked(&destination).0).exclusive(),
            &destination,
        );
        let _downgrading = writer.release().unwrap();
        let _reader = warm_lease(&destination);
    }

    #[test]
    fn an_upgrade_is_busy_while_another_reader_holds_shared() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::new();
        let destination = tree.destination();
        let first = stale_lease(&destination);
        let second = stale_lease(&destination);
        let first = first.release().unwrap();
        assert_busy(first.exclusive(), &destination);
        let (_exclusive, observed) = second.release().unwrap().exclusive().unwrap();
        assert_eq!(observed, Freshness::Stale);
    }

    #[test]
    fn the_lease_survives_replacement_of_the_venv() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        let held = exclusive_lease(&destination);
        fs::remove_dir_all(&destination.venv).unwrap();
        fs::create_dir(&destination.venv).unwrap();
        assert!(destination.lease_file.is_file());
        assert_busy(unlocked(&destination).shared(), &destination);
        drop(held);
    }

    #[test]
    fn exclusive_acquisition_reports_a_synchronization_made_while_unlocked() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::new();
        let destination = tree.destination();
        let upgrading = stale_lease(&destination).release().unwrap();
        make_warm(&destination);
        let (_exclusive, observed) = upgrading.exclusive().unwrap();
        assert_eq!(observed, Freshness::Warm);
    }

    #[test]
    fn reacquiring_shared_detects_each_intervening_change() {
        let _gate = super::super::test_gate::leasing();
        let changes: [fn(&Destination); 3] = [
            |destination| set_modified(&destination.selected_cli.join("uv.lock"), LATER),
            |destination| fs::write(destination.stamp(), encode_stamp(b"/other")).unwrap(),
            |destination| fs::remove_file(destination.entrypoint()).unwrap(),
        ];
        for change in changes {
            let tree = Tree::warm();
            let destination = tree.destination();
            let downgrading = exclusive_lease(&destination).release().unwrap();
            change(&destination);
            assert_busy(downgrading.shared(), &destination);
        }
    }

    #[test]
    fn reacquiring_shared_against_a_new_writer_is_busy() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        let downgrading = exclusive_lease(&destination).release().unwrap();
        let _other = exclusive_lease(&destination);
        assert_busy(downgrading.shared(), &destination);
    }

    #[test]
    fn invalidation_removes_the_stamp_and_publication_restores_it() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        let invalidated = exclusive_lease(&destination).invalidate().unwrap();
        assert!(!destination.stamp().exists());
        assert_eq!(observed(&destination), Freshness::Stale);

        // The reference file brackets the completion time without reading a clock.
        let reference = tree.root.join("reference");
        fs::write(&reference, b"").unwrap();
        let before = fs::metadata(&reference).unwrap().modified().unwrap();
        let exclusive = invalidated.publish().unwrap();
        fs::write(&reference, b"after").unwrap();
        let after = fs::metadata(&reference).unwrap().modified().unwrap();

        let mut expected = b"winter-sync-v1\n".to_vec();
        for byte in tree.cli.as_os_str().as_bytes() {
            expected.extend(format!("{byte:02x}").bytes());
        }
        expected.push(b'\n');
        assert_eq!(fs::read(destination.stamp()).unwrap(), expected);
        let modified = fs::metadata(destination.stamp())
            .unwrap()
            .modified()
            .unwrap();
        assert!(before <= modified && modified <= after);
        assert_eq!(names(&destination.venv), [STAMP_NAME, "bin"]);
        let downgrading = exclusive.release().unwrap();
        let _warm = downgrading.shared().unwrap();
    }

    #[test]
    fn an_absent_stamp_or_venv_is_already_invalid() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::new();
        let destination = tree.destination();
        drop(exclusive_lease(&destination).invalidate().unwrap());
        assert!(!destination.venv.exists());
    }

    #[test]
    fn failed_invalidation_is_a_setup_error_that_leaves_the_venv_untouched() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        let exclusive = exclusive_lease(&destination);
        fs::remove_file(destination.stamp()).unwrap();
        write_at(&destination.stamp().join("child"), b"kept", INPUT_TIME);
        let contents = names(&destination.venv);
        assert_setup(exclusive.invalidate(), &destination.stamp());
        assert_eq!(names(&destination.venv), contents);
        assert_eq!(
            fs::read(destination.stamp().join("child")).unwrap(),
            b"kept"
        );
    }

    #[test]
    fn failed_publication_leaves_no_stamp_and_no_temporary_file() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        let invalidated = exclusive_lease(&destination).invalidate().unwrap();
        fs::create_dir(destination.stamp()).unwrap();
        assert_setup(invalidated.publish(), &destination.stamp());
        assert_eq!(names(&destination.venv), [STAMP_NAME, "bin"]);
        assert!(destination.stamp().is_dir());

        let missing = Tree::new();
        let destination = missing.destination();
        let invalidated = exclusive_lease(&destination).invalidate().unwrap();
        match invalidated.publish() {
            Err(LegacyError::Setup { path, .. }) => {
                assert_eq!(path.parent().unwrap(), destination.venv);
            }
            other => panic!("expected Setup, got {other:?}"),
        }
        assert!(!destination.venv.exists());
    }

    /// Whether `fd` is above the standard streams and closes on exec.
    fn is_private(fd: &OwnedFd) -> bool {
        // SAFETY: querying descriptor flags has no preconditions.
        let flags = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_GETFD) };
        fd.as_raw_fd() > libc::STDERR_FILENO && flags != -1 && flags & libc::FD_CLOEXEC != 0
    }

    /// Takes a lease through every state. The error is the position, counted from one, of the
    /// first state whose descriptor was not private.
    fn private_through_every_state(destination: &Destination) -> Result<(), u8> {
        fn check(fd: &OwnedFd, state: u8) -> Result<(), u8> {
            if is_private(fd) { Ok(()) } else { Err(state) }
        }
        let unlocked = unlocked(destination);
        check(&unlocked.0.fd, 1)?;
        fs::remove_file(destination.stamp()).unwrap();
        let Shared::Stale(stale) = unlocked.shared().unwrap() else {
            panic!("expected a stale venv");
        };
        check(&stale.0.fd, 2)?;
        let upgrading = stale.release().unwrap();
        check(&upgrading.0.fd, 3)?;
        let (exclusive, _) = upgrading.exclusive().unwrap();
        check(&exclusive.0.fd, 4)?;
        let invalidated = exclusive.invalidate().unwrap();
        check(&invalidated.0.fd, 5)?;
        let exclusive = invalidated.publish().unwrap();
        check(&exclusive.0.fd, 6)?;
        let downgrading = exclusive.release().unwrap();
        check(&downgrading.handle.fd, 7)?;
        let warm = downgrading.shared().unwrap();
        check(&warm.0.fd, 8)?;
        check(&warm.into_fd(), 9)
    }

    #[test]
    fn lease_descriptors_stay_private_through_every_state() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        assert_eq!(private_through_every_state(&tree.destination()), Ok(()));
    }

    #[test]
    fn the_descriptor_from_a_warm_lease_still_holds_it() {
        let _gate = super::super::test_gate::leasing();
        let tree = Tree::warm();
        let destination = tree.destination();
        let fd = warm_lease(&destination).into_fd();
        assert_busy(
            Upgrading(unlocked(&destination).0).exclusive(),
            &destination,
        );
        drop(fd);
    }

    const CHILD_CLI: &str = "WINTER_TEST_CLOSED_STREAMS_CLI";
    // The child has no streams to report on, so each failed claim has its own exit status.
    const CHILD_PASSED: i32 = 42;
    const CHILD_OPEN_FAILED: i32 = 43;
    const CHILD_OPENED_NOT_PRIVATE: i32 = 44;
    const CHILD_OPEN_FILLED_A_STREAM: i32 = 45;
    const CHILD_STATES_FILLED_A_STREAM: i32 = 46;
    /// Plus the position of the state whose descriptor was not private.
    const CHILD_STATE_NOT_PRIVATE: i32 = 50;

    fn closed(fd: RawFd) -> bool {
        // SAFETY: querying descriptor flags has no preconditions.
        unsafe { libc::fcntl(fd, libc::F_GETFD) == -1 }
    }

    /// Runs only as the child of the test below, which owns the streams it closes.
    #[test]
    fn closed_streams_child() {
        let Some(cli) = std::env::var_os(CHILD_CLI) else {
            return;
        };
        let destination = Destination::resolve(Path::new(&cli), &[]).unwrap();
        // The Rust runtime reopens streams closed before `main`, so close them here.
        for fd in 0..=2 {
            // SAFETY: nothing in this child holds a standard stream as an owned value.
            unsafe { libc::close(fd) };
        }
        // Exiting here keeps the test runner from writing to the closed streams.
        std::process::exit(closed_streams_status(&destination));
    }

    fn closed_streams_status(destination: &Destination) -> i32 {
        let Ok(unlocked) = destination.clone().open() else {
            return CHILD_OPEN_FAILED;
        };
        if !is_private(&unlocked.0.fd) {
            return CHILD_OPENED_NOT_PRIVATE;
        }
        if !(0..=2).all(closed) {
            return CHILD_OPEN_FILLED_A_STREAM;
        }
        drop(unlocked);
        if let Err(state) = private_through_every_state(destination) {
            return CHILD_STATE_NOT_PRIVATE + i32::from(state);
        }
        if !(0..=2).all(closed) {
            return CHILD_STATES_FILLED_A_STREAM;
        }
        CHILD_PASSED
    }

    #[test]
    fn closed_standard_streams_stay_closed() {
        let _gate = super::super::test_gate::spawning();
        let tree = Tree::warm();
        let module = module_path!().split_once("::").unwrap().1;
        let mut command = Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", &format!("{module}::closed_streams_child")])
            .arg("--test-threads=1")
            .env_clear()
            .env(CHILD_CLI, &tree.cli)
            .current_dir(&tree.root)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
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
        assert_eq!(status.code(), Some(CHILD_PASSED));
    }
}
