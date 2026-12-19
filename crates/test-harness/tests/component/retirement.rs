//! Retirement through the host cache facade, confined to a temporary tree.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{MetadataExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use winter_platform::{
    CacheError, CacheView, HostFiles, HostVersionCache, InstallError, InstallOutcome, Limits,
    Publication, Release, ReleaseSource, Removed, Retirement, Role, SourceError, Version,
    VersionCache,
};
use winter_test_harness::{
    ArchiveVariant, HOST_TARGET, StandIn, build_fixture_archive, write_cached_component,
};

use super::{locking, snapshot};

fn release() -> Release {
    Release {
        role: Role::Hub,
        version: Version::parse("1.2.3").unwrap(),
        target: HOST_TARGET,
    }
}

fn cache() -> HostVersionCache<'static> {
    HostVersionCache::new(
        &HostFiles,
        Limits {
            lock_wait: Duration::from_millis(300),
            lock_poll: Duration::from_millis(20),
            ..Limits::DEFAULT
        },
    )
}

struct Tree {
    dir: tempfile::TempDir,
    home: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap().join("cache");
        fs::create_dir(&home).unwrap();
        Self { dir, home }
    }

    fn version(&self) -> PathBuf {
        self.home.join("winter/versions/hub/1.2.3")
    }

    fn entry(&self) -> PathBuf {
        self.version().join(HOST_TARGET)
    }

    fn lock(&self) -> PathBuf {
        self.version().join(format!("{HOST_TARGET}.lock"))
    }

    fn write(&self) {
        write_cached_component(&self.home, "hub", "1.2.3", StandIn::Script("exit 0\n")).unwrap();
    }
}

#[test]
fn absent_is_unchanged_and_absent() {
    let _gate = locking();
    let tree = Tree::new();
    let mut removal = cache().begin(&tree.home, &release()).unwrap();
    assert!(matches!(removal.detach().unwrap(), Publication::Unchanged));
    assert!(matches!(removal.finish().unwrap(), Removed::Absent));
    assert!(!tree.entry().exists());
    assert!(tree.lock().is_file());
}

#[test]
fn valid_and_corrupt_entries_detach_and_finish_without_touching_siblings() {
    let _gate = locking();
    for corrupt in [false, true] {
        let tree = Tree::new();
        tree.write();
        if corrupt {
            fs::write(tree.entry().join("component.toml"), "bad [").unwrap();
        }
        let sibling = tree.version().join("other-target");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("keep"), "sibling").unwrap();
        symlink(&sibling, tree.entry().join("outside-link")).unwrap();
        let before = snapshot(&sibling);
        let entry_inode = fs::metadata(tree.entry()).unwrap().ino();
        let mut removal = cache().begin(&tree.home, &release()).unwrap();
        assert!(matches!(removal.detach().unwrap(), Publication::Committed));
        assert!(!tree.entry().exists());
        let staged: Vec<_> = fs::read_dir(tree.version())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(&format!(".staging-{HOST_TARGET}-remove-"))
            })
            .collect();
        assert_eq!(staged.len(), 1);
        assert_eq!(fs::metadata(&staged[0]).unwrap().ino(), entry_inode);
        assert!(matches!(removal.finish().unwrap(), Removed::Detached));
        assert!(!staged[0].exists());
        assert_eq!(snapshot(&sibling), before);
        assert!(tree.version().is_dir());
        assert!(tree.lock().is_file());
    }
}

#[test]
fn dropping_before_detach_preserves_the_entry() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write();
    let before = snapshot(&tree.entry());
    let removal = cache().begin(&tree.home, &release()).unwrap();
    drop(removal);
    assert_eq!(snapshot(&tree.entry()), before);
}

#[test]
fn detach_refuses_a_replaced_target_and_preserves_both_entries() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write();
    let mut removal = cache().begin(&tree.home, &release()).unwrap();
    let original = tree.version().join("original-aside");
    fs::rename(tree.entry(), &original).unwrap();
    tree.write();
    fs::write(tree.entry().join("replacement"), "new").unwrap();
    let original_before = snapshot(&original);
    let replacement_before = snapshot(&tree.entry());

    assert!(matches!(removal.detach(), Err(CacheError::Changed)));
    drop(removal);
    assert_eq!(snapshot(&original), original_before);
    assert_eq!(snapshot(&tree.entry()), replacement_before);
}

#[test]
fn shared_entry_and_target_lock_refuse_within_the_limit() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write();
    let held = cache().hold(&tree.home, &release()).unwrap();
    let start = Instant::now();
    assert!(matches!(
        cache().begin(&tree.home, &release()),
        Err(CacheError::Busy(_))
    ));
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(tree.entry().exists());
    drop(held);

    let lock = OpenOptions::new().write(true).open(tree.lock()).unwrap();
    // SAFETY: the file descriptor remains open for the duration of the lock.
    let result = unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    assert_eq!(result, 0, "target lock: {}", io::Error::last_os_error());
    let start = Instant::now();
    assert!(matches!(
        cache().begin(&tree.home, &release()),
        Err(CacheError::Busy(_))
    ));
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(tree.entry().exists());
    drop(lock);
    assert!(cache().begin(&tree.home, &release()).is_ok());
}

fn link_aside(path: &Path) {
    let aside = path.with_extension("aside");
    fs::rename(path, &aside).unwrap();
    symlink(aside.file_name().unwrap(), path).unwrap();
}

#[test]
fn linked_parents_lock_and_target_are_refused() {
    let _gate = locking();
    for part in ["winter", "role", "version", "lock", "target"] {
        let tree = Tree::new();
        tree.write();
        File::create(tree.lock()).unwrap();
        let path = match part {
            "winter" => tree.home.join("winter"),
            "role" => tree.home.join("winter/versions/hub"),
            "version" => tree.version(),
            "lock" => tree.lock(),
            _ => tree.entry(),
        };
        link_aside(&path);
        let before = snapshot(tree.dir.path());
        assert!(cache().begin(&tree.home, &release()).is_err(), "{part}");
        assert_eq!(snapshot(tree.dir.path()), before, "{part}");
    }
}

#[test]
fn recovery_removes_only_matching_staging_without_following_internal_links() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write();
    let outside = tree.dir.path().join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("decoy"), "keep").unwrap();
    let abandoned = tree
        .version()
        .join(format!(".staging-{HOST_TARGET}-remove-123-456"));
    fs::create_dir(&abandoned).unwrap();
    fs::write(abandoned.join("garbage"), "remove").unwrap();
    symlink(&outside, abandoned.join("link")).unwrap();
    let sibling = tree.version().join(".staging-other-target-remove-123-456");
    fs::create_dir(&sibling).unwrap();
    fs::write(sibling.join("keep"), "sibling").unwrap();
    let malformed = tree
        .version()
        .join(format!(".staging-{HOST_TARGET}-remove-not-a-nonce"));
    fs::create_dir(&malformed).unwrap();
    fs::write(malformed.join("keep"), "malformed").unwrap();
    let unrelated = tree.version().join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    fs::write(unrelated.join("keep"), "unrelated").unwrap();
    let outside_before = snapshot(&outside);
    let sibling_before = snapshot(&sibling);
    let malformed_before = snapshot(&malformed);
    let unrelated_before = snapshot(&unrelated);
    let entry_before = snapshot(&tree.entry());
    drop(cache().begin(&tree.home, &release()).unwrap());
    assert!(!abandoned.exists());
    assert_eq!(snapshot(&outside), outside_before);
    assert_eq!(snapshot(&sibling), sibling_before);
    assert_eq!(snapshot(&malformed), malformed_before);
    assert_eq!(snapshot(&unrelated), unrelated_before);
    assert_eq!(snapshot(&tree.entry()), entry_before);
}

struct ArchiveSource(Vec<u8>);

impl ReleaseSource for ArchiveSource {
    fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
        Ok(Sha256::digest(&self.0).into())
    }

    fn download(&self, _: &Release, into: &mut dyn io::Write) -> Result<String, SourceError> {
        into.write_all(&self.0).unwrap();
        Ok("https://example.invalid/fixture.tar.xz".into())
    }
}

#[test]
fn linked_home_and_ancestor_support_install_recovery_and_retirement() {
    let _gate = locking();
    let archive = build_fixture_archive(
        "winter-hub",
        HOST_TARGET,
        b"#!/bin/sh\nexit 0\n",
        ArchiveVariant::Valid,
    )
    .unwrap();
    let source = ArchiveSource(archive.archive);
    for linked_home in [false, true] {
        let tree = Tree::new();
        let link = tree.dir.path().join("link");
        symlink(&tree.home, &link).unwrap();
        let home = if linked_home {
            link
        } else {
            link.join("nested")
        };
        assert!(matches!(
            cache().install(&release(), &home, &source).unwrap(),
            InstallOutcome::Fetched { .. }
        ));
        let version = home.join("winter/versions/hub/1.2.3");
        let abandoned = version.join(format!(".staging-{HOST_TARGET}-remove-123-456"));
        fs::create_dir(&abandoned).unwrap();
        fs::write(abandoned.join("garbage"), "remove").unwrap();
        let mut removal = cache().begin(&home, &release()).unwrap();
        assert!(!abandoned.exists());
        assert!(matches!(removal.detach().unwrap(), Publication::Committed));
        assert!(matches!(removal.finish().unwrap(), Removed::Detached));
        assert!(!version.join(HOST_TARGET).exists());
        assert!(version.join(format!("{HOST_TARGET}.lock")).is_file());
    }
}

#[test]
fn install_waits_for_detached_removal_guard() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write();
    let archive = build_fixture_archive(
        "winter-hub",
        HOST_TARGET,
        b"#!/bin/sh\nexit 0\n",
        ArchiveVariant::Valid,
    )
    .unwrap();
    let source = ArchiveSource(archive.archive);
    let mut removal = cache().begin(&tree.home, &release()).unwrap();
    assert!(matches!(removal.detach().unwrap(), Publication::Committed));
    assert!(!tree.entry().exists());

    let start = Instant::now();
    assert!(matches!(
        cache().install(&release(), &tree.home, &source),
        Err(InstallError::LockTimeout { .. })
    ));
    assert!(start.elapsed() < Duration::from_secs(3));
    assert!(!tree.entry().exists());

    drop(removal);
    assert!(matches!(
        cache().install(&release(), &tree.home, &source).unwrap(),
        InstallOutcome::Fetched { .. }
    ));
    assert!(tree.entry().join("component.toml").is_file());
}

#[test]
fn installer_recovers_matching_removals_on_hit() {
    installer_recovers(true);
}

#[test]
fn installer_recovers_matching_removals_on_fetch() {
    installer_recovers(false);
}

#[test]
fn installer_hit_without_lock_does_not_create_one_or_sweep() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write();
    let abandoned = tree
        .version()
        .join(format!(".staging-{HOST_TARGET}-remove-123-456"));
    fs::create_dir(&abandoned).unwrap();
    fs::write(abandoned.join("keep"), "keep").unwrap();
    let before = snapshot(&tree.home);
    let source = ArchiveSource(Vec::new());
    assert!(matches!(
        cache().install(&release(), &tree.home, &source).unwrap(),
        InstallOutcome::AlreadyPresent
    ));
    assert!(!tree.lock().exists());
    assert_eq!(snapshot(&tree.home), before);
}

fn installer_recovers(present: bool) {
    let _gate = locking();
    let archive = build_fixture_archive(
        "winter-hub",
        HOST_TARGET,
        b"#!/bin/sh\nexit 0\n",
        ArchiveVariant::Valid,
    )
    .unwrap();
    let source = ArchiveSource(archive.archive);
    {
        let tree = Tree::new();
        if present {
            tree.write();
            File::create(tree.lock()).unwrap();
        } else {
            fs::create_dir_all(tree.version()).unwrap();
        }
        let before_entry = present.then(|| snapshot(&tree.entry()));
        let outside = tree.dir.path().join("outside");
        fs::create_dir(&outside).unwrap();
        fs::write(outside.join("decoy"), "keep").unwrap();
        let abandoned = tree
            .version()
            .join(format!(".staging-{HOST_TARGET}-remove-123-456"));
        fs::create_dir(&abandoned).unwrap();
        fs::write(abandoned.join("garbage"), "remove").unwrap();
        symlink(&outside, abandoned.join("link")).unwrap();
        let sibling = tree.version().join(".staging-other-target-remove-123-456");
        fs::create_dir(&sibling).unwrap();
        fs::write(sibling.join("keep"), "sibling").unwrap();
        let malformed = tree
            .version()
            .join(format!(".staging-{HOST_TARGET}-remove-not-a-nonce"));
        fs::create_dir(&malformed).unwrap();
        fs::write(malformed.join("keep"), "malformed").unwrap();
        let outside_before = snapshot(&outside);
        let sibling_before = snapshot(&sibling);
        let malformed_before = snapshot(&malformed);

        let outcome = cache().install(&release(), &tree.home, &source).unwrap();
        if present {
            assert!(matches!(outcome, InstallOutcome::AlreadyPresent));
            assert_eq!(snapshot(&tree.entry()), before_entry.unwrap());
        } else {
            assert!(matches!(outcome, InstallOutcome::Fetched { .. }));
            assert!(tree.entry().join("component.toml").is_file());
        }
        assert!(!abandoned.exists(), "present={present}");
        assert_eq!(snapshot(&outside), outside_before);
        assert_eq!(snapshot(&sibling), sibling_before);
        assert_eq!(snapshot(&malformed), malformed_before);
    }
}
