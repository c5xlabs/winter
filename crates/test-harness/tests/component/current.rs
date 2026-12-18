//! `current`: the effective selection of every role from one observation and one inspection of
//! each selected entry, rendered to its reply.

use super::*;
use winter_platform::{
    CacheError, CacheView, Entry, HeldEntry, HostFiles, HostVersionCache, Limits, Management,
    Release, Version, current, current_reply,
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

/// The host files, recording every path read.
#[derive(Default)]
struct Counted(RefCell<Vec<PathBuf>>);

impl ConfigFiles for Counted {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.0.borrow_mut().push(path.to_owned());
        HostFiles.read(path)
    }
}

/// The host cache view, recording every inspection and refusing to enumerate or hold.
struct Inspected<'a> {
    cache: HostVersionCache<'a>,
    seen: RefCell<Vec<(Role, String)>>,
}

impl CacheView for Inspected<'_> {
    fn versions(&self, _: &Path, _: Role, _: &'static str) -> Result<Vec<Version>, CacheError> {
        panic!("current enumerates no cached versions")
    }

    fn inspect(&self, home: &Path, release: &Release) -> Result<Entry, CacheError> {
        let version = release.version.as_str().to_owned();
        self.seen.borrow_mut().push((release.role, version));
        self.cache.inspect(home, release)
    }

    fn hold(&self, _: &Path, _: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        panic!("current holds nothing")
    }
}

struct Shown {
    stdout: String,
    stderr: String,
    exit_code: u8,
    reads: Vec<PathBuf>,
    inspected: Vec<(Role, String)>,
}

fn show(tree: &Tree) -> Shown {
    let files = Counted::default();
    let view = Inspected {
        cache: HostVersionCache::new(&HostFiles, Limits::DEFAULT),
        seen: RefCell::default(),
    };
    let reply = current_reply(&current(&tree.env, &files, &view));
    Shown {
        stdout: String::from_utf8(reply.stdout).unwrap(),
        stderr: String::from_utf8(reply.stderr).unwrap(),
        exit_code: reply.exit_code,
        reads: files.0.into_inner(),
        inspected: view.seen.into_inner(),
    }
}

fn cache(tree: &Tree, role: &str, version: &str) -> PathBuf {
    write_cached_component(&tree.env.cache_home, role, version, StandIn::Script("")).unwrap()
}

#[test]
fn a_hidden_malformed_default_never_defeats_a_pin_and_only_selected_entries_are_inspected() {
    let _gate = locking();
    let tree = tree();
    for version in ["1.9.0", "1.10.0"] {
        cache(&tree, "workspace", version);
    }
    cache(&tree, "hub", "1.0.0");
    let pin = tree.env.cwd.join(".winter/config.toml");
    let directory = tree.env.cwd.join(".winterrc");
    let user = tree.env.config_home.join("winter/config.toml");
    write(&pin, "[versions]\nworkspace = \"1.9.0\"\n");
    write(
        &directory,
        "[versions]\nhub = \"2.0.0\"\nrunner = \"3.0.0\"\n",
    );
    write(&user, "[versions]\nworkspace = 1\n");
    let before = snapshot(&tree.root);

    let shown = show(&tree);

    assert_eq!(shown.exit_code, 0, "{}", shown.stderr);
    assert!(shown.stderr.is_empty());
    assert_eq!(
        shown.stdout,
        format!(
            "workspace 1.9.0 pin {} installed\nhub 2.0.0 directory {} missing\n\
             runner 3.0.0 directory {} missing\n",
            pin.display(),
            directory.display(),
            directory.display()
        )
    );
    assert!(!shown.reads.contains(&user), "{:?}", shown.reads);
    for path in &shown.reads {
        let times = shown.reads.iter().filter(|other| *other == path).count();
        assert_eq!(times, 1, "{} read {times} times", path.display());
    }
    assert_eq!(
        shown.inspected,
        [
            (Role::Workspace, "1.9.0".to_owned()),
            (Role::Hub, "2.0.0".to_owned()),
            (Role::Runner, "3.0.0".to_owned())
        ]
    );
    assert_eq!(snapshot(&tree.root), before);
}

#[test]
fn a_reached_malformed_default_fails_only_the_roles_it_decides() {
    let _gate = locking();
    let tree = tree();
    write(
        &tree.env.cwd.join(".winter/config.toml"),
        "[versions]\nworkspace = \"1.0.0\"\n",
    );
    write(&tree.env.config_home.join("winter/config.toml"), "not toml");
    let shown = show(&tree);
    assert_eq!(shown.exit_code, 1);
    assert!(
        shown.stdout.starts_with("workspace 1.0.0 pin "),
        "{}",
        shown.stdout
    );
    assert!(
        shown
            .stdout
            .ends_with(" missing\nhub - invalid\nrunner - invalid\n"),
        "{}",
        shown.stdout
    );
    let lines: Vec<_> = shown
        .stderr
        .lines()
        .filter(|l| l.starts_with("winter:"))
        .collect();
    assert_eq!(lines.len(), 2, "{}", shown.stderr);
    assert!(lines[0].starts_with("winter: cannot inspect hub: invalid configuration "));
    assert!(lines[1].starts_with("winter: cannot inspect runner: invalid configuration "));
    assert_eq!(shown.inspected, [(Role::Workspace, "1.0.0".to_owned())]);
}

#[test]
fn an_invalid_entry_keeps_its_row_and_empty_roots_stay_empty() {
    let _gate = locking();
    let tree = tree();
    let before = snapshot(&tree.root);
    let shown = show(&tree);
    assert_eq!(shown.exit_code, 0);
    assert!(shown.inspected.is_empty());
    assert_eq!(snapshot(&tree.root), before);
    assert!(!tree.env.cache_home.exists() && !tree.env.config_home.exists());

    let broken = cache(&tree, "hub", "1.0.0");
    fs::remove_file(&broken).unwrap();
    write(
        &tree.env.cwd.join(".winterrc"),
        "[versions]\nhub = \"1.0.0\"\n",
    );
    let shown = show(&tree);
    assert_eq!(shown.exit_code, 1);
    assert!(
        shown.stdout.contains(" invalid\nrunner - unselected"),
        "{}",
        shown.stdout
    );
    assert!(
        shown
            .stderr
            .starts_with("winter: cannot inspect hub 1.0.0: invalid cache entry"),
        "{}",
        shown.stderr
    );
}

#[test]
fn the_facade_routes_current_and_answers_its_help_and_usage_alone() {
    assert_eq!(
        foundation(argv(&["--offline", "current"])).unwrap(),
        Request::Manage(Management::Current)
    );
    let help = reply(argv(&["current", "--help"]));
    assert!(help.exit_code == 0 && help.stderr.is_empty());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("Usage: winter current")
    );
    for bad in [&["current", "hub"][..], &["current", "--all"]] {
        let usage = reply(argv(bad));
        assert!(usage.exit_code == 2 && usage.stdout.is_empty(), "{bad:?}");
    }
}
