//! `HostUserDefaults` through the facade, in a temporary tree.

use std::fs;
use std::io;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use winter_platform::{
    DefaultError, HostUserDefaults, Limits, LockedDefaults, Publication, Role, UserDefaults,
    Version,
};
use winter_test_harness::{RuntimeFixture, Termination};

use super::{lock_holder, locking, spawning};

struct Tree {
    root: tempfile::TempDir,
}

impl Tree {
    fn new() -> Self {
        Self {
            root: tempfile::tempdir().unwrap(),
        }
    }

    /// A config root that does not exist yet.
    fn home(&self) -> PathBuf {
        self.root.path().join("config")
    }

    fn dir(&self) -> PathBuf {
        self.home().join("winter")
    }

    fn config(&self) -> PathBuf {
        self.dir().join("config.toml")
    }

    fn cache(&self) -> PathBuf {
        self.root.path().join("cache")
    }

    fn lock_file(&self) -> PathBuf {
        winter_test_harness::lock_holder::defaults_lock(&self.dir(), &self.cache())
    }

    fn prepare_lock(&self) {
        fs::create_dir_all(self.dir()).unwrap();
        fs::create_dir_all(self.cache().join("winter")).unwrap();
    }

    fn write(&self, content: &str) {
        fs::create_dir_all(self.dir()).unwrap();
        fs::write(self.config(), content).unwrap();
    }

    fn lock(&self) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        HostUserDefaults::new(Limits::DEFAULT).lock(&self.home(), &self.cache())
    }
}

fn version(text: &str) -> Version {
    Version::parse(text).unwrap()
}

fn store(
    holder: &mut dyn LockedDefaults,
    expected: Option<&str>,
    next: Option<&str>,
) -> Result<Publication, DefaultError> {
    holder.store(
        Role::Hub,
        expected.map(version).as_ref(),
        next.map(version).as_ref(),
    )
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn inode(path: &Path) -> u64 {
    fs::metadata(path).unwrap().ino()
}

#[test]
fn a_set_creates_private_files_and_a_missing_config_root() {
    let _gate = locking();
    let tree = Tree::new();
    let mut holder = tree.lock().unwrap();
    assert_eq!(holder.read().unwrap(), None);
    assert!(!tree.config().exists());
    let outcome = store(holder.as_mut(), None, Some("1.0.0")).unwrap();
    assert!(matches!(outcome, Publication::Committed), "{outcome:?}");
    assert_eq!(
        holder.read().unwrap().unwrap(),
        b"[versions]\nhub = \"1.0.0\"\n"
    );
    assert_eq!(fs::read_dir(tree.dir()).unwrap().count(), 1);
    for dir in [
        tree.home(),
        tree.dir(),
        tree.cache(),
        tree.cache().join("winter"),
    ] {
        assert_eq!(mode(&dir) & !0o700, 0, "{}", dir.display());
    }
    for file in [tree.config(), tree.lock_file()] {
        assert_eq!(mode(&file) & !0o600, 0, "{}", file.display());
    }
}

#[test]
fn coincident_cache_and_config_directories_need_no_separate_lock_file() {
    let _gate = locking();
    let tree = Tree::new();
    let defaults = HostUserDefaults::new(Limits {
        lock_wait: Duration::ZERO,
        ..Limits::DEFAULT
    });
    let mut holder = defaults.lock(&tree.home(), &tree.home()).unwrap();
    store(holder.as_mut(), None, Some("1.0.0")).unwrap();
    assert!(matches!(
        defaults.lock(&tree.home(), &tree.cache()),
        Err(DefaultError::Busy(_))
    ));
    drop(holder);

    let alias = tree.root.path().join("alias");
    fs::create_dir(&alias).unwrap();
    symlink(tree.dir(), alias.join("winter")).unwrap();
    let mut holder = defaults.lock(&tree.home(), &alias).unwrap();
    store(holder.as_mut(), Some("1.0.0"), None).unwrap();
    assert!(tree.config().is_file());
    assert_eq!(fs::read_dir(tree.dir()).unwrap().count(), 1);
}

#[test]
fn a_missing_cache_component_before_parent_traversal_cannot_hide_config_writes() {
    let _gate = locking();
    let tree = Tree::new();
    tree.write("[versions]\nhub = \"1.0.0\"\n");
    let alias = tree.root.path().join("alias");
    symlink(tree.dir(), &alias).unwrap();
    let defaults = HostUserDefaults::new(Limits::DEFAULT);
    for path in [
        "missing/../config/winter",
        "another/../alias/sub/cache",
        "third/../config/winter/stray/../../outside",
    ] {
        let cache = tree.root.path().join(path);
        let mut holder = defaults.lock(&tree.home(), &cache).unwrap();
        store(holder.as_mut(), Some("1.0.0"), None).unwrap();
        assert_eq!(fs::read_dir(tree.dir()).unwrap().count(), 1, "{path}");
        store(holder.as_mut(), None, Some("1.0.0")).unwrap();
    }
}

#[test]
fn a_nested_cache_never_adds_directories_or_locks_to_the_config_tree() {
    let _gate = locking();
    let tree = Tree::new();
    let defaults = HostUserDefaults::new(Limits::DEFAULT);
    let nested = tree.dir().join("cache");
    store(
        defaults.lock(&tree.home(), &nested).unwrap().as_mut(),
        None,
        Some("1.0.0"),
    )
    .unwrap();
    assert!(!nested.exists());
    assert_eq!(fs::read_dir(tree.dir()).unwrap().count(), 1);

    let existing = nested.join("winter");
    fs::create_dir_all(&existing).unwrap();
    let alias = tree.root.path().join("alias");
    symlink(&nested, &alias).unwrap();
    store(
        defaults.lock(&tree.home(), &alias).unwrap().as_mut(),
        Some("1.0.0"),
        None,
    )
    .unwrap();
    assert_eq!(fs::read_dir(existing).unwrap().count(), 0);
}

#[test]
fn aliases_contend_across_cold_caches_and_edits_survive_cache_removal() {
    let _gate = locking();
    let tree = Tree::new();
    let mut holder = tree.lock().unwrap();
    let alias = tree.root.path().join("alias");
    symlink(tree.home(), &alias).unwrap();
    let other = tree.root.path().join("other-cache");
    let quick = HostUserDefaults::new(Limits {
        lock_wait: Duration::ZERO,
        ..Limits::DEFAULT
    });
    for cache in [&tree.cache(), &other] {
        assert!(matches!(
            quick.lock(&alias, cache),
            Err(DefaultError::Busy(_))
        ));
    }
    store(holder.as_mut(), None, Some("1.0.0")).unwrap();
    drop(holder);
    fs::remove_dir_all(tree.cache()).unwrap();
    let legacy = tree.dir().join("config.toml.lock");
    fs::write(&legacy, "legacy").unwrap();
    let old_lock = fs::File::open(&legacy).unwrap();
    old_lock.try_lock().unwrap();
    store(tree.lock().unwrap().as_mut(), Some("1.0.0"), Some("2.0.0")).unwrap();
    assert!(tree.lock_file().is_file());
    assert_eq!(fs::read_to_string(legacy).unwrap(), "legacy");
}

#[test]
fn identical_sets_and_absent_clears_do_not_publish() {
    let _gate = locking();
    let tree = Tree::new();
    let mut holder = tree.lock().unwrap();
    let outcome = store(holder.as_mut(), None, None).unwrap();
    assert!(matches!(outcome, Publication::Unchanged), "{outcome:?}");
    assert!(!tree.config().exists());

    tree.write("[versions]\nhub = \"1.0.0\"\n");
    let before = inode(&tree.config());
    let outcome = store(holder.as_mut(), Some("1.0.0"), Some("1.0.0")).unwrap();
    assert!(matches!(outcome, Publication::Unchanged), "{outcome:?}");
    assert_eq!(inode(&tree.config()), before);

    tree.write("theme = 1\n");
    let outcome = store(holder.as_mut(), None, None).unwrap();
    assert!(matches!(outcome, Publication::Unchanged), "{outcome:?}");
    assert_eq!(inode(&tree.config()), before);
}

#[test]
fn an_expected_value_the_file_does_not_hold_is_stale() {
    let _gate = locking();
    let tree = Tree::new();
    let content = "[versions]\nhub = \"1.0.0\"\n";
    tree.write(content);
    let mut holder = tree.lock().unwrap();
    for (expected, next) in [
        (Some("2.0.0"), Some("3.0.0")),
        (None, Some("1.0.0")),
        (None, None),
    ] {
        let error = store(holder.as_mut(), expected, next).unwrap_err();
        assert!(matches!(error, DefaultError::Stale), "{error:?}");
    }
    assert_eq!(fs::read_to_string(tree.config()).unwrap(), content);
}

#[test]
fn malformed_files_and_invalid_recognised_keys_are_refused_and_kept() {
    let _gate = locking();
    for content in [
        "[versions\n",
        "versions = 1\n",
        "[versions]\nhub = 1\n",
        "[versions]\nhub = \"latest\"\n",
        "[versions]\nhub = \"1.0.0\"\nrunner = \"latest\"\n",
    ] {
        let tree = Tree::new();
        tree.write(content);
        let mut holder = tree.lock().unwrap();
        let read = holder.read().unwrap_err();
        assert!(matches!(read, DefaultError::Invalid(_)), "{read:?}");
        let stored = store(holder.as_mut(), None, Some("2.0.0")).unwrap_err();
        assert!(matches!(stored, DefaultError::Invalid(_)), "{stored:?}");
        assert_eq!(fs::read_to_string(tree.config()).unwrap(), content);
    }
}

/// Both operations refuse the path the holder was given.
fn assert_unsafe(tree: &Tree) {
    let mut holder = tree.lock().unwrap();
    for error in [
        holder.read().map(drop).unwrap_err(),
        store(holder.as_mut(), None, Some("2.0.0"))
            .map(drop)
            .unwrap_err(),
    ] {
        assert!(
            matches!(&error, DefaultError::UnsafePath(path) if *path == tree.config()),
            "{error:?}"
        );
    }
}

fn mkfifo(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    // SAFETY: `path` is NUL-terminated.
    let made = unsafe { libc::mkfifo(path.as_ptr(), 0o600) };
    assert_eq!(made, 0, "{}", io::Error::last_os_error());
}

#[test]
fn a_config_that_is_not_a_singly_linked_regular_file_is_refused() {
    let _gate = locking();

    let linked = Tree::new();
    linked.write("");
    fs::hard_link(linked.config(), linked.dir().join("second")).unwrap();
    assert_unsafe(&linked);

    let symbolic = Tree::new();
    symbolic.write("");
    let target = symbolic.dir().join("target");
    fs::rename(symbolic.config(), &target).unwrap();
    symlink(&target, symbolic.config()).unwrap();
    assert_unsafe(&symbolic);
    assert_eq!(fs::read_link(symbolic.config()).unwrap(), target);

    let directory = Tree::new();
    fs::create_dir_all(directory.config()).unwrap();
    assert_unsafe(&directory);

    let fifo = Tree::new();
    fs::create_dir_all(fifo.dir()).unwrap();
    mkfifo(&fifo.config());
    // A blocking open of a fifo never returns, so the refusal is awaited rather than called.
    let (refused, refusal) = mpsc::channel();
    thread::spawn(move || {
        assert_unsafe(&fifo);
        refused.send(()).unwrap();
    });
    refusal.recv_timeout(Duration::from_secs(10)).unwrap();
}

#[test]
fn a_lock_file_that_is_not_a_regular_file_is_refused() {
    let _gate = locking();
    let symbolic = Tree::new();
    symbolic.prepare_lock();
    symlink("elsewhere", symbolic.lock_file()).unwrap();
    let directory = Tree::new();
    directory.prepare_lock();
    fs::create_dir_all(directory.lock_file()).unwrap();
    let fifo = Tree::new();
    fifo.prepare_lock();
    mkfifo(&fifo.lock_file());
    for tree in [symbolic, directory, fifo] {
        let error = tree.lock().map(drop).unwrap_err();
        assert!(
            matches!(&error, DefaultError::UnsafePath(path) if *path == tree.lock_file()),
            "{error:?}"
        );
    }
}

#[test]
fn a_symlinked_config_directory_is_written_through() {
    let _gate = locking();
    let tree = Tree::new();
    let dotfiles = tree.root.path().join("dotfiles");
    fs::create_dir_all(&dotfiles).unwrap();
    fs::create_dir_all(tree.home()).unwrap();
    symlink(&dotfiles, tree.dir()).unwrap();
    store(tree.lock().unwrap().as_mut(), None, Some("1.0.0")).unwrap();
    assert!(fs::symlink_metadata(tree.dir()).unwrap().is_symlink());
    assert!(dotfiles.join("config.toml").is_file());
}

#[test]
fn a_held_lock_is_busy_until_released_and_persists_across_publications() {
    let _gate = spawning();
    let tree = Tree::new();
    tree.prepare_lock();
    fs::write(tree.lock_file(), "kept").unwrap();
    let lock = inode(&tree.lock_file());
    let runtime = RuntimeFixture::new().unwrap();
    let abandoned = tree.dir().join(".config.toml.tmp-1");
    fs::write(&abandoned, "a live holder's").unwrap();
    let release = runtime.path().join("release-the-lock");
    let holder = lock_holder::hold_lock(&runtime, &tree.lock_file(), &release);

    let quick = Limits {
        lock_wait: Duration::from_millis(100),
        lock_poll: Duration::from_millis(10),
        ..Limits::DEFAULT
    };
    let error = HostUserDefaults::new(quick)
        .lock(&tree.home(), &tree.cache())
        .map(drop)
        .unwrap_err();
    assert!(
        matches!(&error, DefaultError::Busy(path) if *path == tree.lock_file()),
        "{error:?}"
    );

    assert!(abandoned.exists(), "only a lock holder sweeps");

    fs::write(&release, "").unwrap();
    assert_eq!(holder.finish().unwrap().termination, Termination::Code(0));
    store(tree.lock().unwrap().as_mut(), None, Some("1.0.0")).unwrap();
    store(tree.lock().unwrap().as_mut(), Some("1.0.0"), Some("2.0.0")).unwrap();
    assert!(!abandoned.exists());
    assert_eq!(inode(&tree.lock_file()), lock);
    assert_eq!(fs::read_to_string(tree.lock_file()).unwrap(), "kept");
}
