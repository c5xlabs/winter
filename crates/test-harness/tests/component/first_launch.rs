//! Ordinary invocation: the selected release acquired on the host cache, or, with no selection,
//! the latest stable release saved as the user default before its handoff is built.

use super::*;
use winter_platform::{
    Access, CatalogError, DefaultError, Dispatched, HostFiles, HostUserDefaults, HostVersionCache,
    InstallError, InstallOutcome, LaunchFailure, Limits, LockedDefaults, Publication, Published,
    Release, ReleaseCatalog, ReleaseSource, SourceError, UserDefaults, Version, VersionCache,
    prepare_launch,
};
use winter_test_harness::{HOST_TARGET, StandIn, write_cached_component};

struct Tree {
    _dir: tempfile::TempDir,
    env: DispatchEnv,
    user: PathBuf,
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
    let user = env.config_home.join("winter/config.toml");
    Tree {
        _dir: dir,
        env,
        user,
    }
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn cache(tree: &Tree, role: &str, version: &str) {
    write_cached_component(&tree.env.cache_home, role, version, StandIn::Script("")).unwrap();
}

fn entry(tree: &Tree, role: &str, version: &str) -> PathBuf {
    tree.env
        .cache_home
        .join("winter/versions")
        .join(role)
        .join(version)
        .join(HOST_TARGET)
}

/// A release client whose catalog lists hub 2.0.0 and 1.0.0 and whose source has nothing,
/// recording every request.
#[derive(Default)]
struct Client(RefCell<Vec<String>>);

impl ReleaseCatalog for Client {
    fn releases(&self, role: Role, _: &'static str) -> Result<Vec<Published>, CatalogError> {
        self.0
            .borrow_mut()
            .push(format!("catalog {}", role_name(role)));
        Ok(["1.0.0", "2.0.0", "3.0.0-rc.1"]
            .map(|version| Published {
                version: Version::parse(version).unwrap(),
                prerelease: version.contains('-'),
            })
            .into())
    }
}

impl ReleaseSource for Client {
    fn checksum(&self, release: &Release) -> Result<[u8; 32], SourceError> {
        self.0
            .borrow_mut()
            .push(format!("checksum {}", release.version.as_str()));
        Err(SourceError::UnknownVersion {
            repository: "c5xlabs/winter-fleet".into(),
        })
    }

    fn download(&self, _: &Release, _: &mut dyn io::Write) -> Result<String, SourceError> {
        panic!("no checksum, no download")
    }
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Workspace => "workspace",
        Role::Hub => "hub",
        Role::Runner => "runner",
    }
}

/// A cache that publishes a verified stand-in of every release it is asked to install, as a
/// successful fetch does.
struct Publishing;

impl VersionCache for Publishing {
    fn install(
        &self,
        release: &Release,
        cache_home: &Path,
        _: &dyn ReleaseSource,
    ) -> Result<InstallOutcome, InstallError> {
        write_cached_component(
            cache_home,
            role_name(release.role),
            release.version.as_str(),
            StandIn::Script(""),
        )
        .unwrap();
        Ok(InstallOutcome::Fetched { sync_warning: None })
    }
}

/// User defaults whose every store fails before its rename.
struct Refusing;

impl UserDefaults for Refusing {
    fn lock(&self, _: &Path, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        Ok(Box::new(Refusing))
    }
}

impl LockedDefaults for Refusing {
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError> {
        Ok(None)
    }

    fn store(
        &mut self,
        _: Role,
        _: Option<&Version>,
        _: Option<&Version>,
    ) -> Result<Publication, DefaultError> {
        Err(DefaultError::Io("/config".into(), io::Error::other("full")))
    }
}

fn launch(
    tree: &Tree,
    role: Role,
    client: Option<&Client>,
    cache: &dyn VersionCache,
    defaults: &dyn UserDefaults,
) -> Dispatched {
    let view = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    let access = match client {
        Some(client) => Access::Online {
            catalog: client,
            source: client,
        },
        None => Access::Offline,
    };
    let request = DispatchRequest {
        role,
        args: vec!["--native".into()],
    };
    prepare_launch(
        request, &tree.env, &HostFiles, defaults, &view, cache, access,
    )
}

fn host(tree: &Tree, role: Role, client: Option<&Client>) -> Dispatched {
    let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    launch(
        tree,
        role,
        client,
        &cache,
        &HostUserDefaults::new(Limits::DEFAULT),
    )
}

#[test]
fn a_selected_hit_neither_discovers_nor_installs_nor_saves() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "hub", "1.0.0");
    write(
        &tree.env.cwd.join(".winterrc"),
        "[versions]\nhub = \"1.0.0\"\n",
    );
    let client = Client::default();
    let dispatched = host(&tree, Role::Hub, Some(&client));
    let prepared = dispatched.prepared.unwrap();
    assert_eq!(prepared.selection.version.as_str(), "1.0.0");
    assert_eq!(prepared.request.args, ["--native"]);
    assert!(client.0.borrow().is_empty(), "{:?}", client.0.borrow());
    assert!(dispatched.saved.is_none() && dispatched.warnings.is_empty());
    assert!(!tree.user.exists());
}

#[test]
fn a_masked_invalid_default_does_not_block_a_pin() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "workspace", "1.0.0");
    write(
        &tree.env.cwd.join(".winter/config.toml"),
        "[versions]\nworkspace = \"1.0.0\"\n",
    );
    write(&tree.user, "[versions]\nworkspace = 2\n");
    let before = fs::read(&tree.user).unwrap();
    let client = Client::default();
    let prepared = host(&tree, Role::Workspace, Some(&client))
        .prepared
        .unwrap();
    assert!(matches!(
        prepared.selection.source,
        SelectionSource::Pin { .. }
    ));
    assert!(client.0.borrow().is_empty());
    assert_eq!(fs::read(&tree.user).unwrap(), before);
}

#[test]
fn a_selected_miss_acquires_only_that_release() {
    let _gate = locking();
    let tree = tree();
    write(
        &tree.env.cwd.join(".winterrc"),
        "[versions]\nhub = \"1.0.0\"\n",
    );
    let client = Client::default();
    let dispatched = launch(
        &tree,
        Role::Hub,
        Some(&client),
        &Publishing,
        &HostUserDefaults::new(Limits::DEFAULT),
    );
    assert_eq!(
        dispatched.prepared.unwrap().selection.version.as_str(),
        "1.0.0"
    );
    assert!(client.0.borrow().is_empty(), "{:?}", client.0.borrow());
    assert!(dispatched.saved.is_none());
    assert!(!tree.user.exists());
}

#[test]
fn a_first_launch_saves_the_highest_stable_release_it_holds() {
    let _gate = locking();
    let tree = tree();
    write(&tree.user, "# mine\n[versions]\nworkspace = \"9.0.0\"\n");
    let client = Client::default();
    let dispatched = launch(
        &tree,
        Role::Hub,
        Some(&client),
        &Publishing,
        &HostUserDefaults::new(Limits::DEFAULT),
    );
    let prepared = dispatched.prepared.unwrap();
    assert_eq!(prepared.selection.version.as_str(), "2.0.0");
    assert_eq!(
        prepared.selection.source,
        SelectionSource::UserDefault {
            file: tree.user.clone()
        }
    );
    let saved = dispatched.saved.unwrap();
    assert_eq!(saved.version.as_str(), "2.0.0");
    assert!(matches!(saved.publication, Publication::Committed));
    assert_eq!(*client.0.borrow(), ["catalog hub"]);
    assert_eq!(
        fs::read_to_string(&tree.user).unwrap(),
        "# mine\n[versions]\nworkspace = \"9.0.0\"\nhub = \"2.0.0\"\n"
    );
}

/// What every refused launch below must leave as it was: no handoff, no default and no release
/// but those already there.
fn refused(tree: &Tree, dispatched: Dispatched) -> LaunchFailure {
    assert!(dispatched.saved.is_none());
    let user = fs::read_to_string(&tree.user).unwrap_or_default();
    assert!(!user.contains("hub = \"2.0.0\""), "{user}");
    match dispatched.prepared {
        Ok(_) => panic!("a refused launch was prepared"),
        Err(failure) => failure,
    }
}

#[test]
fn a_configuration_error_stops_before_any_lookup_or_selection() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "hub", "2.0.0");
    let rc = tree.env.cwd.join(".winterrc");
    write(&rc, "[versions]\nhub = \"not a version\"\n");
    let client = Client::default();
    let failure = refused(&tree, host(&tree, Role::Hub, Some(&client)));
    assert!(
        matches!(&failure, LaunchFailure::Dispatch(DispatchError::InvalidConfig { file, .. }) if *file == rc),
        "{failure:?}"
    );
    assert!(client.0.borrow().is_empty());
    assert!(!tree.user.exists());
}

#[test]
fn a_failed_fetch_saves_nothing_and_tries_no_other_release() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "hub", "1.0.0");
    let client = Client::default();
    let failure = refused(&tree, host(&tree, Role::Hub, Some(&client)));
    assert!(
        matches!(
            failure,
            LaunchFailure::Dispatch(DispatchError::Install { .. })
        ),
        "{failure:?}"
    );
    assert_eq!(*client.0.borrow(), ["catalog hub", "checksum 2.0.0"]);
    assert!(!tree.user.exists());
}

#[test]
fn an_invalid_entry_of_the_latest_release_is_refused_without_a_fetch() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "hub", "1.0.0");
    write(
        &entry(&tree, "hub", "2.0.0").join("component.toml"),
        "handoff = 9\n",
    );
    let client = Client::default();
    let failure = refused(&tree, host(&tree, Role::Hub, Some(&client)));
    assert!(
        matches!(
            failure,
            LaunchFailure::Dispatch(DispatchError::InvalidManifest { .. })
        ),
        "{failure:?}"
    );
    assert_eq!(*client.0.borrow(), ["catalog hub"]);
}

#[test]
fn a_failed_save_launches_nothing_and_keeps_the_verified_release() {
    let _gate = locking();
    let tree = tree();
    let client = Client::default();
    let failure = refused(
        &tree,
        launch(&tree, Role::Hub, Some(&client), &Publishing, &Refusing),
    );
    assert!(
        matches!(&failure, LaunchFailure::Save { version, .. } if version.as_str() == "2.0.0"),
        "{failure:?}"
    );
    assert!(
        entry(&tree, "hub", "2.0.0")
            .join("component.toml")
            .is_file()
    );
    // The release stays usable: a later launch holds it without another fetch.
    let client = Client::default();
    write(&tree.user, "[versions]\nhub = \"2.0.0\"\n");
    assert!(host(&tree, Role::Hub, Some(&client)).prepared.is_ok());
    assert!(client.0.borrow().is_empty());
}

#[test]
fn offline_an_unselected_role_is_not_guessed_from_the_cache() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "hub", "2.0.0");
    let failure = refused(&tree, host(&tree, Role::Hub, None));
    assert!(
        matches!(
            failure,
            LaunchFailure::Dispatch(DispatchError::NoSelection { .. })
        ),
        "{failure:?}"
    );
    assert!(!tree.user.exists());
}
