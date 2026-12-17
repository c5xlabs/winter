//! `list`: the local inventory from one observation of the selection files and one inspection
//! per cached version, rendered to its reply.

use super::*;
use winter_platform::{
    CacheError, CacheView, Entry, HeldEntry, HostFiles, HostVersionCache, Limits, Management,
    Release, Version, inventory_reply, list_local,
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

/// The host cache view, recording every inspection and refusing to hold.
struct Inspected<'a> {
    cache: HostVersionCache<'a>,
    seen: RefCell<Vec<(Role, String)>>,
}

impl CacheView for Inspected<'_> {
    fn versions(
        &self,
        home: &Path,
        role: Role,
        target: &'static str,
    ) -> Result<Vec<Version>, CacheError> {
        self.cache.versions(home, role, target)
    }

    fn inspect(&self, home: &Path, release: &Release) -> Result<Entry, CacheError> {
        let version = release.version.as_str().to_owned();
        self.seen.borrow_mut().push((release.role, version));
        self.cache.inspect(home, release)
    }

    fn hold(&self, _: &Path, _: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        panic!("a listing holds nothing")
    }
}

struct Listed {
    stdout: String,
    stderr: String,
    exit_code: u8,
    reads: Vec<PathBuf>,
    inspected: Vec<(Role, String)>,
}

fn list(tree: &Tree, role: Option<Role>) -> Listed {
    let files = Counted::default();
    let view = Inspected {
        cache: HostVersionCache::new(&HostFiles, Limits::DEFAULT),
        seen: RefCell::default(),
    };
    let reply = inventory_reply(&list_local(role, &tree.env, &files, &view));
    Listed {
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
fn one_observation_separates_a_hidden_default_a_missing_winner_and_no_selection() {
    let _gate = locking();
    let tree = tree();
    for version in ["1.9.0", "1.10.0", "1.2.0"] {
        cache(&tree, "workspace", version);
    }
    cache(&tree, "runner", "3.0.0");
    let pin = tree.env.cwd.join(".winter/config.toml");
    let directory = tree.env.cwd.join(".winterrc");
    let user = tree.env.config_home.join("winter/config.toml");
    write(&pin, "[versions]\nworkspace = \"1.9.0\"\n");
    write(&directory, "[versions]\nhub = \"2.0.0\"\n");
    write(
        &user,
        "[versions]\nworkspace = \"1.10.0\"\nhub = \"2.1.0\"\n",
    );
    let before = snapshot(&tree.root);

    let listed = list(&tree, None);

    assert_eq!(listed.exit_code, 0, "{}", listed.stderr);
    assert!(listed.stderr.is_empty());
    assert_eq!(
        listed.stdout,
        format!(
            "workspace 1.10.0 installed default\n\
             workspace 1.9.0 installed selected pin {}\n\
             workspace 1.2.0 installed\n\
             hub 2.1.0 missing default\n\
             hub 2.0.0 missing selected directory {}\n\
             hub none installed\n\
             runner 3.0.0 installed\n\
             runner - unselected\n",
            pin.display(),
            directory.display()
        )
    );
    for path in &listed.reads {
        let times = listed.reads.iter().filter(|other| *other == path).count();
        assert_eq!(times, 1, "{} read {times} times", path.display());
    }
    assert!(listed.reads.contains(&user));
    for seen in &listed.inspected {
        let times = listed
            .inspected
            .iter()
            .filter(|other| *other == seen)
            .count();
        assert_eq!(times, 1, "{seen:?} inspected {times} times");
    }
    assert_eq!(listed.inspected.len(), 6);
    assert_eq!(snapshot(&tree.root), before);
}

#[test]
fn a_named_role_lists_only_itself_and_empty_roots_stay_empty() {
    let _gate = locking();
    let tree = tree();
    let before = snapshot(&tree.root);
    let listed = list(&tree, Some(Role::Hub));
    assert_eq!(listed.stdout, "hub - unselected\nhub none installed\n");
    assert_eq!(listed.exit_code, 0);
    assert!(listed.inspected.is_empty());
    assert_eq!(snapshot(&tree.root), before);
    assert!(!tree.env.cache_home.exists() && !tree.env.config_home.exists());

    let all = list(&tree, None);
    assert_eq!(
        all.stdout,
        "workspace - unselected\nworkspace none installed\nhub - unselected\nhub none \
         installed\nrunner - unselected\nrunner none installed\n"
    );
}

#[test]
fn an_invalid_entry_or_selection_fails_its_role_and_keeps_the_others() {
    let _gate = locking();
    let tree = tree();
    let broken = cache(&tree, "hub", "1.0.0");
    fs::remove_file(&broken).unwrap();
    cache(&tree, "hub", "0.9.0");
    cache(&tree, "runner", "3.0.0");
    write(
        &tree.env.cwd.join(".winter/config.toml"),
        "[versions]\nworkspace = 1\n",
    );

    let listed = list(&tree, None);

    assert_eq!(listed.exit_code, 1);
    assert_eq!(
        listed.stdout,
        "hub 1.0.0 invalid\nhub 0.9.0 installed\nhub - unselected\n\
         runner 3.0.0 installed\nrunner - unselected\n"
    );
    let lines: Vec<_> = listed.stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{}", listed.stderr);
    assert!(lines[0].starts_with("winter: cannot list workspace: invalid configuration "));
    assert!(lines[1].starts_with("winter: cannot list hub 1.0.0: invalid cache entry"));
}

#[test]
fn the_facade_routes_list_and_answers_its_help_and_usage_alone() {
    assert_eq!(
        foundation(argv(&["--offline", "list", "runner", "--available"])).unwrap(),
        Request::Manage(Management::List {
            role: Some(Role::Runner),
            available: true
        })
    );
    let help = reply(argv(&["list", "--help"]));
    assert!(help.exit_code == 0 && help.stderr.is_empty());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("--available")
    );
    for bad in [
        &["list", "--available"][..],
        &["list", "fleet"],
        &["list", "hub", "x"],
    ] {
        let usage = reply(argv(bad));
        assert!(usage.exit_code == 2 && usage.stdout.is_empty(), "{bad:?}");
    }
}
