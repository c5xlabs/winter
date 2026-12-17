//! `which`: the effective selection's held entry, read without installing, running or writing.

use super::*;
use winter_platform::{
    HostFiles, HostVersionCache, Limits, Management, ReleaseAccess, manage_failure_reply, which,
};
use winter_test_harness::{HOST_TARGET, StandIn, write_cached_component};

struct Tree {
    _dir: tempfile::TempDir,
    root: PathBuf,
    env: DispatchEnv,
}

fn tree() -> Tree {
    let dir = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(dir.path()).unwrap();
    fs::create_dir_all(root.join("work")).unwrap();
    let env = DispatchEnv {
        cwd: root.join("work"),
        config_home: root.join("config"),
        cache_home: root.join("cache"),
        target: HOST_TARGET,
        inherited: vec![],
    };
    Tree {
        _dir: dir,
        root,
        env,
    }
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn locate(tree: &Tree, role: Role) -> Result<PathBuf, DispatchError> {
    let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    which(role, &tree.env, &HostFiles, &cache)
}

#[test]
fn the_effective_pin_wins_over_a_masked_invalid_default_and_nothing_is_written() {
    let _gate = locking();
    let tree = tree();
    let pinned = write_cached_component(
        &tree.env.cache_home,
        "workspace",
        "1.0.0",
        StandIn::Script(""),
    )
    .unwrap();
    write_cached_component(
        &tree.env.cache_home,
        "workspace",
        "2.0.0",
        StandIn::Script(""),
    )
    .unwrap();
    write(
        &tree.env.cwd.join(".winter/config.toml"),
        "[versions]\nworkspace = \"1.0.0\"\n",
    );
    write(
        &tree.env.config_home.join("winter/config.toml"),
        "[versions]\nworkspace = \"not a version\"\n",
    );
    let before = snapshot(&tree.root);

    assert_eq!(locate(&tree, Role::Workspace).unwrap(), pinned);

    assert_eq!(snapshot(&tree.root), before);
    // The guard is gone: the entry can be taken exclusively at once.
    let entry = fs::File::open(pinned.parent().unwrap().parent().unwrap()).unwrap();
    // SAFETY: flock takes no pointers, and `entry` is open.
    let exclusive =
        || unsafe { libc::flock(entry.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while !exclusive() {
        assert!(std::time::Instant::now() < deadline, "which kept its guard");
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
}

#[test]
fn the_user_default_is_effective_only_without_a_local_selection() {
    let _gate = locking();
    let tree = tree();
    let default =
        write_cached_component(&tree.env.cache_home, "runner", "3.1.0", StandIn::Script(""))
            .unwrap();
    write(
        &tree.env.config_home.join("winter/config.toml"),
        "[versions]\nrunner = \"3.1.0\"\n",
    );
    assert_eq!(locate(&tree, Role::Runner).unwrap(), default);
}

#[test]
fn the_facade_routes_which_and_answers_its_help_and_usage_alone() {
    assert_eq!(
        foundation(argv(&["--offline", "which", "runner"])).unwrap(),
        Request::Manage(Management::Which(Role::Runner))
    );
    let help = reply(argv(&["which", "--help"]));
    assert!(help.exit_code == 0 && help.stderr.is_empty());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("winter which <ROLE>")
    );
    for bad in [&["which"][..], &["which", "fleet"], &["which", "hub", "x"]] {
        let usage = reply(argv(bad));
        assert!(usage.exit_code == 2 && usage.stdout.is_empty(), "{bad:?}");
    }
    let root = String::from_utf8(reply(argv(&[])).stdout).unwrap();
    assert!(root.contains("  which "), "{root}");
}

#[test]
fn empty_roots_stay_empty_and_nothing_is_installed() {
    let _gate = locking();
    let tree = tree();
    let before = snapshot(&tree.root);
    let error = locate(&tree, Role::Workspace).unwrap_err();
    assert!(
        matches!(error, DispatchError::NoSelection { .. }),
        "{error:?}"
    );

    write(
        &tree.env.cwd.join(".winterrc"),
        "[versions]\nworkspace = \"1.0.0\"\n",
    );
    let before_missing = snapshot(&tree.root);
    let error = locate(&tree, Role::Workspace).unwrap_err();
    assert!(
        matches!(error, DispatchError::NotCached { .. }),
        "{error:?}"
    );
    assert_eq!(snapshot(&tree.root), before_missing);
    assert!(!tree.env.cache_home.exists() && !tree.env.config_home.exists());
    assert_eq!(before.len(), 1, "only the working directory exists");

    let reply = manage_failure_reply(
        &Management::Which(Role::Workspace),
        error,
        &[],
        ReleaseAccess::Offline,
    );
    assert!(reply.stdout.is_empty() && reply.exit_code == 1);
}

#[test]
fn an_invalid_effective_selection_or_entry_is_refused() {
    let _gate = locking();
    let tree = tree();
    write(&tree.env.cwd.join(".winterrc"), "[versions]\nhub = 1\n");
    let error = locate(&tree, Role::Hub).unwrap_err();
    assert!(
        matches!(error, DispatchError::InvalidConfig { .. }),
        "{error:?}"
    );

    write(
        &tree.env.cwd.join(".winterrc"),
        "[versions]\nhub = \"1.0.0\"\n",
    );
    let executable =
        write_cached_component(&tree.env.cache_home, "hub", "1.0.0", StandIn::Script("")).unwrap();
    fs::remove_file(&executable).unwrap();
    let error = locate(&tree, Role::Hub).unwrap_err();
    assert!(matches!(error, DispatchError::Cache { .. }), "{error:?}");
}
