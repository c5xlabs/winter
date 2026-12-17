//! `run`: the handoff of an exact release named on the command line, acquired on the host cache
//! without reading any selection, catalog or default.

use super::*;
use winter_platform::{
    HostFiles, HostVersionCache, Launch, Limits, Release, ReleaseSource, RunRequest, SourceError,
    Version, prepare_run,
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
        inherited: vec![("WINTER_HUB_RELEASE_REPO".into(), "a/fork".into())],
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

/// Selections of another release in every file a dispatch would read, one of them invalid.
fn select_others(tree: &Tree) {
    write(
        &tree.env.cwd.join(".winterrc"),
        "[versions]\nhub = \"2.0.0\"\n",
    );
    write(
        &tree.env.config_home.join("winter/config.toml"),
        "[versions]\nhub = 1\n",
    );
}

/// A source that has no release at all, and records every one it is asked for.
#[derive(Default)]
struct Empty(RefCell<Vec<Release>>);

impl ReleaseSource for Empty {
    fn checksum(&self, release: &Release) -> Result<[u8; 32], SourceError> {
        self.0.borrow_mut().push(release.clone());
        Err(SourceError::UnknownVersion {
            repository: "c5xlabs/winter-hub".into(),
        })
    }

    fn download(&self, release: &Release, _: &mut dyn io::Write) -> Result<String, SourceError> {
        self.0.borrow_mut().push(release.clone());
        panic!("nothing was published to download")
    }
}

fn request(version: &str, args: &[&str]) -> RunRequest {
    RunRequest {
        role: Role::Hub,
        version: Version::parse(version).unwrap(),
        args: args.iter().map(OsString::from).collect(),
    }
}

fn launch(tree: &Tree, request: RunRequest, source: Option<&dyn ReleaseSource>) -> Launch {
    let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    prepare_run(request, &tree.env, &cache, &cache, source)
}

#[test]
fn a_cached_release_is_prepared_whatever_is_selected_and_the_source_is_not_asked() {
    let _gate = locking();
    let tree = tree();
    let executable =
        write_cached_component(&tree.env.cache_home, "hub", "1.0.0", StandIn::Script("")).unwrap();
    write_cached_component(&tree.env.cache_home, "hub", "2.0.0", StandIn::Script("")).unwrap();
    select_others(&tree);
    let before = snapshot(&tree.root);
    let source = Empty::default();

    let Launch { prepared, warning } =
        launch(&tree, request("1.0.0", &["--", "--help"]), Some(&source));

    let prepared = prepared.unwrap();
    assert!(warning.is_none());
    assert_eq!(prepared.request.executable, executable);
    assert_eq!(prepared.request.args, ["--", "--help"]);
    assert_eq!(prepared.selection.source, SelectionSource::Argument);
    assert_eq!(prepared.entry.release().version.as_str(), "1.0.0");
    assert!(
        prepared
            .request
            .env
            .iter()
            .any(|(key, value)| key == "WINTER_INVOKED_AS" && value == "winter hub")
    );
    assert!(source.0.borrow().is_empty());
    drop(prepared);
    assert_eq!(snapshot(&tree.root), before);
}

#[test]
fn an_offline_miss_is_not_cached_and_writes_nothing() {
    let _gate = locking();
    let tree = tree();
    write_cached_component(&tree.env.cache_home, "hub", "2.0.0", StandIn::Script("")).unwrap();
    select_others(&tree);
    let before = snapshot(&tree.root);

    let error = launch(&tree, request("1.0.0", &[]), None)
        .prepared
        .err()
        .unwrap();

    assert!(
        matches!(&error, DispatchError::NotCached { selection, .. }
            if selection.source == SelectionSource::Argument
                && selection.version.as_str() == "1.0.0"),
        "{error:?}"
    );
    assert_eq!(snapshot(&tree.root), before);
}

#[test]
fn a_failed_acquisition_asks_for_that_release_once_and_prepares_no_other() {
    let _gate = locking();
    let tree = tree();
    write_cached_component(&tree.env.cache_home, "hub", "2.0.0", StandIn::Script("")).unwrap();
    select_others(&tree);
    let source = Empty::default();

    let Launch { prepared, warning } = launch(&tree, request("1.0.0", &[]), Some(&source));

    let error = prepared.err().unwrap();
    assert!(
        matches!(&error, DispatchError::Install { selection, .. }
            if selection.version.as_str() == "1.0.0"),
        "{error:?}"
    );
    assert!(warning.is_none());
    let asked = source.0.borrow();
    assert_eq!(asked.len(), 1, "{asked:?}");
    assert_eq!(asked[0].version.as_str(), "1.0.0");
    assert_eq!(asked[0].role, Role::Hub);
}

#[test]
fn an_unusable_entry_is_refused_without_fetching_or_falling_back() {
    let _gate = locking();
    let tree = tree();
    let executable =
        write_cached_component(&tree.env.cache_home, "hub", "1.0.0", StandIn::Script("")).unwrap();
    write_cached_component(&tree.env.cache_home, "hub", "2.0.0", StandIn::Script("")).unwrap();
    fs::remove_file(&executable).unwrap();
    let source = Empty::default();

    let error = launch(&tree, request("1.0.0", &[]), Some(&source))
        .prepared
        .err()
        .unwrap();

    assert!(
        matches!(&error, DispatchError::Cache { selection, .. }
            if selection.version.as_str() == "1.0.0"),
        "{error:?}"
    );
    assert!(source.0.borrow().is_empty());
}

#[test]
fn the_facade_routes_run_and_answers_its_help_and_usage_alone() {
    assert_eq!(
        foundation(argv(&[
            "--offline",
            "run",
            "runner",
            "1.0.0",
            "--",
            "--offline"
        ]))
        .unwrap(),
        Request::Run(RunRequest {
            role: Role::Runner,
            version: Version::parse("1.0.0").unwrap(),
            args: vec!["--offline".into()],
        })
    );
    let help = reply(argv(&["run", "--help"]));
    assert!(help.exit_code == 0 && help.stderr.is_empty());
    assert!(
        String::from_utf8(help.stdout)
            .unwrap()
            .contains("winter run <ROLE> <VERSION> -- [ARG]...")
    );
    for bad in [
        &["run", "hub", "1.0.0"][..],
        &["run", "hub", "latest", "--"],
        &["run", "hub", "--"],
    ] {
        let usage = reply(argv(bad));
        assert!(usage.exit_code == 2 && usage.stdout.is_empty(), "{bad:?}");
    }
}
