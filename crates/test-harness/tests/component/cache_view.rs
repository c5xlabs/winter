//! `HostVersionCache` as a `CacheView` over a temporary cache tree.

use std::collections::BTreeMap;
use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use winter_platform::{
    CacheError, CacheView, Entry, EntryFault, HostFiles, HostVersionCache, Limits, Release, Role,
    Version, ensure_ready,
};
use winter_test_harness::{HOST_TARGET, StandIn, write_cached_component};

use super::{locking, snapshot};

/// Never created: a cached executable would create it by running.
const MARKER: &str = "/nonexistent-winter-fixture/cached-executable-ran";

fn release(role: Role, version: &str) -> Release {
    Release {
        role,
        version: Version::parse(version).unwrap(),
        target: HOST_TARGET,
    }
}

fn hub() -> Release {
    release(Role::Hub, "1.2.3")
}

fn cache() -> HostVersionCache<'static> {
    HostVersionCache::new(&HostFiles, Limits::DEFAULT)
}

struct Tree {
    _dir: tempfile::TempDir,
    home: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let home = fs::canonicalize(dir.path()).unwrap().join("cache");
        fs::create_dir_all(&home).unwrap();
        Self { _dir: dir, home }
    }

    fn write(&self, role: &str, version: &str) -> PathBuf {
        let body = format!(": > '{MARKER}'\n");
        let executable =
            write_cached_component(&self.home, role, version, StandIn::Script(&body)).unwrap();
        executable.parent().unwrap().parent().unwrap().to_owned()
    }

    fn entry(&self) -> PathBuf {
        self.home
            .join("winter/versions/hub/1.2.3")
            .join(HOST_TARGET)
    }

    fn manifest(&self, text: &str) {
        fs::write(self.entry().join("component.toml"), text).unwrap();
    }

    fn inspect(&self) -> Entry {
        cache().inspect(&self.home, &hub()).unwrap()
    }

    fn all(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        snapshot(&self.home)
    }
}

fn manifest_with(executable: &str, handoff: u32) -> String {
    format!(
        "role = \"hub\"\nversion = \"1.2.3\"\ntarget = \"{HOST_TARGET}\"\nhandoff = {handoff}\n\
         executable = \"{executable}\"\n"
    )
}

fn root() -> bool {
    // SAFETY: geteuid takes no arguments.
    unsafe { libc::geteuid() == 0 }
}

#[test]
fn ensure_ready_accepts_a_symlinked_cache_home_offline() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write("hub", "1.2.3");
    let linked_home = tree._dir.path().join("linked-cache");
    symlink(&tree.home, &linked_home).unwrap();
    let before = tree.all();
    let cache = cache();

    let readiness = ensure_ready(&hub(), &linked_home, &cache, &cache, None);
    assert!(readiness.warning.is_none());
    let held = readiness.entry.unwrap();
    assert_eq!(held.release(), &hub());
    assert_eq!(
        held.executable(),
        linked_home
            .join("winter/versions/hub/1.2.3")
            .join(HOST_TARGET)
            .join("bin/winter-hub")
    );
    assert_eq!(tree.all(), before);
}

#[test]
fn an_empty_or_missing_root_stays_absent_and_untouched() {
    let _gate = locking();
    let tree = Tree::new();
    let missing = tree.home.join("missing");
    let cache = cache();
    assert!(
        cache
            .versions(&missing, Role::Hub, HOST_TARGET)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(cache.inspect(&missing, &hub()), Ok(Entry::Absent)));
    assert!(matches!(
        cache.hold(&missing, &hub()),
        Err(CacheError::Missing)
    ));
    assert!(
        cache
            .versions(&tree.home, Role::Hub, HOST_TARGET)
            .unwrap()
            .is_empty()
    );
    assert!(matches!(tree.inspect(), Entry::Absent));
    assert!(!missing.exists());
    assert!(tree.all().is_empty());
}

#[test]
fn enumeration_lists_only_the_requested_role_and_target() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write("hub", "1.2.3");
    tree.write("hub", "1.10.0");
    tree.write("runner", "9.9.9");
    tree.write("workspace", "8.0.0");
    let versions = tree.home.join("winter/versions/hub");
    let other = versions.join("2.0.0/other-target");
    fs::create_dir_all(&other).unwrap();
    fs::write(other.join("component.toml"), "other").unwrap();
    fs::create_dir_all(versions.join("not-a-version").join(HOST_TARGET)).unwrap();
    fs::create_dir_all(versions.join("3.0.0")).unwrap();
    fs::write(versions.join(format!("3.0.0/{HOST_TARGET}.lock")), "").unwrap();
    fs::create_dir_all(versions.join(format!("3.0.0/.staging-{HOST_TARGET}-1"))).unwrap();
    fs::write(versions.join("4.0.0"), "a file").unwrap();
    // An invalid entry is still enumerated, so inspection can report it.
    fs::create_dir_all(versions.join("0.9.0").join(HOST_TARGET)).unwrap();
    let before = tree.all();
    let found = cache()
        .versions(&tree.home, Role::Hub, HOST_TARGET)
        .unwrap();
    let names: Vec<_> = found.iter().map(Version::as_str).collect();
    assert_eq!(names, ["1.10.0", "1.2.3", "0.9.0"]);
    let runner = cache()
        .versions(&tree.home, Role::Runner, HOST_TARGET)
        .unwrap();
    assert_eq!(runner, [Version::parse("9.9.9").unwrap()]);
    assert_eq!(before, tree.all());
    if !root() {
        fs::set_permissions(&versions, fs::Permissions::from_mode(0o000)).unwrap();
        let failed = cache().versions(&tree.home, Role::Hub, HOST_TARGET);
        fs::set_permissions(&versions, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(matches!(failed, Err(CacheError::Io(path, _)) if path == versions));
    }
}

#[test]
fn a_valid_entry_is_ready_at_its_absolute_executable_and_never_runs() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write("hub", "1.2.3");
    let before = tree.all();
    let executable = tree.entry().join("bin/winter-hub");
    assert!(matches!(tree.inspect(), Entry::Ready(path) if path == executable));
    let held = cache().hold(&tree.home, &hub()).unwrap();
    assert_eq!(held.executable(), executable);
    assert_eq!(held.release(), &hub());
    assert_eq!(before, tree.all());
    assert!(!Path::new(MARKER).exists());
}

#[test]
fn a_missing_target_differs_from_a_missing_manifest() {
    let _gate = locking();
    let tree = Tree::new();
    fs::create_dir_all(tree.home.join("winter/versions/hub/1.2.3")).unwrap();
    assert!(matches!(tree.inspect(), Entry::Absent));
    fs::create_dir_all(tree.entry()).unwrap();
    assert!(matches!(
        tree.inspect(),
        Entry::Invalid(EntryFault::Manifest(_))
    ));
    assert!(matches!(
        cache().hold(&tree.home, &hub()),
        Err(CacheError::Invalid(EntryFault::Manifest(_)))
    ));
}

#[test]
fn unusable_entries_never_yield_a_path() {
    let _gate = locking();
    type Fault = fn(&EntryFault) -> bool;
    let manifest: Fault = |f| matches!(f, EntryFault::Manifest(_));
    let handoff: Fault = |f| matches!(f, EntryFault::Handoff(2));
    let unsafe_path: Fault = |f| matches!(f, EntryFault::UnsafePath(_));
    let executable: Fault = |f| matches!(f, EntryFault::Executable(_));
    type Damage = Box<dyn Fn(&Tree)>;
    let cases: Vec<(&str, Damage, Fault)> = vec![
        (
            "malformed identity",
            Box::new(|t: &Tree| t.manifest("role = \"runner\"\n")),
            manifest,
        ),
        ("not TOML", Box::new(|t: &Tree| t.manifest("= =")), manifest),
        (
            "unsupported handoff",
            Box::new(|t: &Tree| t.manifest(&manifest_with("bin/winter-hub", 2))),
            handoff,
        ),
        (
            "climbing executable",
            Box::new(|t: &Tree| t.manifest(&manifest_with("../escape", 1))),
            manifest,
        ),
        (
            "absolute executable",
            Box::new(|t: &Tree| t.manifest(&manifest_with("/bin/sh", 1))),
            manifest,
        ),
        (
            "missing executable",
            Box::new(|t: &Tree| t.manifest(&manifest_with("bin/absent", 1))),
            executable,
        ),
        (
            "directory executable",
            Box::new(|t: &Tree| t.manifest(&manifest_with("bin", 1))),
            executable,
        ),
        (
            "file as parent",
            Box::new(|t: &Tree| t.manifest(&manifest_with("bin/winter-hub/x", 1))),
            executable,
        ),
        (
            "no execute access",
            Box::new(|t: &Tree| {
                fs::set_permissions(
                    t.entry().join("bin/winter-hub"),
                    fs::Permissions::from_mode(0o644),
                )
                .unwrap();
            }),
            executable,
        ),
        (
            "FIFO executable",
            Box::new(|t: &Tree| {
                let path = std::ffi::CString::new(
                    t.entry()
                        .join("bin/fifo")
                        .into_os_string()
                        .into_encoded_bytes(),
                )
                .unwrap();
                // SAFETY: `path` is a valid C string.
                assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o755) }, 0);
                t.manifest(&manifest_with("bin/fifo", 1));
            }),
            executable,
        ),
        (
            "linked executable",
            Box::new(|t: &Tree| {
                let file = t.entry().join("bin/winter-hub");
                fs::rename(&file, t.entry().join("bin/real")).unwrap();
                symlink("real", &file).unwrap();
            }),
            unsafe_path,
        ),
        (
            "linked executable parent",
            Box::new(|t: &Tree| {
                fs::rename(t.entry().join("bin"), t.entry().join("real")).unwrap();
                symlink("real", t.entry().join("bin")).unwrap();
            }),
            unsafe_path,
        ),
        (
            "linked manifest",
            Box::new(|t: &Tree| {
                let file = t.entry().join("component.toml");
                fs::rename(&file, t.entry().join("real.toml")).unwrap();
                symlink("real.toml", &file).unwrap();
            }),
            unsafe_path,
        ),
        (
            "directory manifest",
            Box::new(|t: &Tree| {
                let file = t.entry().join("component.toml");
                fs::remove_file(&file).unwrap();
                fs::create_dir(&file).unwrap();
            }),
            manifest,
        ),
        (
            "linked entry",
            Box::new(|t: &Tree| link_aside(&t.entry())),
            unsafe_path,
        ),
        (
            "linked version",
            Box::new(|t: &Tree| link_aside(t.entry().parent().unwrap())),
            unsafe_path,
        ),
        (
            "linked role",
            Box::new(|t: &Tree| link_aside(&t.home.join("winter/versions/hub"))),
            unsafe_path,
        ),
        (
            "linked cache root",
            Box::new(|t: &Tree| link_aside(&t.home.join("winter"))),
            unsafe_path,
        ),
        (
            "file as entry",
            Box::new(|t: &Tree| {
                fs::remove_dir_all(t.entry()).unwrap();
                fs::write(t.entry(), "file").unwrap();
            }),
            unsafe_path,
        ),
    ];
    for (name, damage, expected) in cases {
        let tree = Tree::new();
        tree.write("hub", "1.2.3");
        damage(&tree);
        // Snapshots read file contents, which would block on a FIFO.
        let fifo = name.starts_with("FIFO");
        let before = (!fifo).then(|| tree.all());
        match tree.inspect() {
            Entry::Invalid(fault) => assert!(expected(&fault), "{name}: {fault:?}"),
            other => panic!("{name}: expected invalid, got {other:?}"),
        }
        match cache().hold(&tree.home, &hub()) {
            Err(CacheError::Invalid(fault)) => assert!(expected(&fault), "{name}: {fault:?}"),
            Err(other) => panic!("{name}: expected invalid hold, got {other:?}"),
            Ok(_) => panic!("{name}: held an unusable entry"),
        }
        if let Some(before) = before {
            assert_eq!(before, tree.all(), "{name}");
        }
    }
    assert!(!Path::new(MARKER).exists());
}

fn link_aside(dir: &Path) {
    let aside = dir.with_extension("real");
    fs::rename(dir, &aside).unwrap();
    symlink(aside.file_name().unwrap(), dir).unwrap();
}

#[test]
fn an_unreadable_manifest_is_a_fault_not_absence() {
    let _gate = locking();
    if root() {
        return;
    }
    let tree = Tree::new();
    tree.write("hub", "1.2.3");
    let file = tree.entry().join("component.toml");
    fs::set_permissions(&file, fs::Permissions::from_mode(0o000)).unwrap();
    assert!(
        matches!(cache().inspect(&tree.home, &hub()), Err(CacheError::Io(path, _)) if path == file)
    );
    assert!(matches!(
        cache().hold(&tree.home, &hub()),
        Err(CacheError::Io(_, _))
    ));
}

#[test]
fn a_hold_after_inspection_sees_only_the_current_entry() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write("hub", "1.2.3");
    assert!(matches!(tree.inspect(), Entry::Ready(_)));
    tree.manifest(&manifest_with("bin/winter-hub", 2));
    assert!(matches!(
        cache().hold(&tree.home, &hub()),
        Err(CacheError::Invalid(EntryFault::Handoff(2)))
    ));

    let tree = Tree::new();
    tree.write("hub", "1.2.3");
    assert!(matches!(tree.inspect(), Entry::Ready(path) if path.ends_with("bin/winter-hub")));
    fs::rename(tree.entry(), tree.home.join("aside")).unwrap();
    tree.write("hub", "1.2.3");
    fs::rename(
        tree.entry().join("bin/winter-hub"),
        tree.entry().join("bin/next"),
    )
    .unwrap();
    let fresh = manifest_with("bin/next", 1);
    tree.manifest(&fresh);
    let held = cache().hold(&tree.home, &hub()).unwrap();
    assert_eq!(held.executable(), tree.entry().join("bin/next"));
    let manifest = tree.entry().join("component.toml");
    assert_eq!(held.manifest().read(&manifest).unwrap(), fresh.as_bytes());
    // The held bytes do not follow a later edit, and no other path is readable.
    tree.manifest("changed");
    assert_eq!(held.manifest().read(&manifest).unwrap(), fresh.as_bytes());
    for other in [
        tree.home.join("aside/component.toml"),
        tree.entry().join("bin/next"),
    ] {
        assert_eq!(
            held.manifest().read(&other).unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
    }
}

#[test]
fn a_held_entry_keeps_a_shared_lock_until_dropped() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write("hub", "1.2.3");
    let held = cache().hold(&tree.home, &hub()).unwrap();
    let second = cache().hold(&tree.home, &hub()).unwrap();
    let probe = fs::File::open(tree.entry()).unwrap();
    let exclusive = || {
        // SAFETY: flock takes no pointers, and `probe` is open.
        unsafe { libc::flock(probe.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    };
    assert!(!exclusive());
    drop(held);
    assert!(!exclusive());
    drop(second);
    // A process another test forks may keep a copy of a closed descriptor until its exec.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !exclusive() {
        assert!(
            std::time::Instant::now() < deadline,
            "the dropped holds kept their lock"
        );
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
}
