//! `use`: one role's user default set or cleared through the facade, against the host user
//! defaults and version cache in a temporary tree, rendered to its reply.

use super::*;
use winter_platform::{
    Access, CacheError, CacheView, CatalogError, Choice, DefaultError, Entry, HeldEntry, HostFiles,
    HostUserDefaults, HostVersionCache, Limits, LockedDefaults, Publication, Published, Release,
    ReleaseAccess, ReleaseCatalog, ReleaseSource, SourceError, UseReport, UserDefaults, Version,
    Wanted, use_default, use_reply,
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

fn cache(tree: &Tree, version: &str) {
    write_cached_component(&tree.env.cache_home, "hub", version, StandIn::Script("")).unwrap();
}

fn exact(version: &str) -> Choice {
    Choice::Set(Wanted::Exact(Version::parse(version).unwrap()))
}

/// A source whose every request fails, recording each one.
#[derive(Default)]
struct Failing(RefCell<Vec<String>>);

impl ReleaseSource for Failing {
    fn checksum(&self, release: &Release) -> Result<[u8; 32], SourceError> {
        let version = release.version.as_str();
        self.0.borrow_mut().push(format!("checksum {version}"));
        Err(SourceError::UnknownVersion {
            repository: "c5xlabs/winter-fleet".into(),
        })
    }

    fn download(&self, _: &Release, _: &mut dyn io::Write) -> Result<String, SourceError> {
        panic!("no checksum, no download")
    }
}

impl ReleaseCatalog for Failing {
    fn releases(&self, _: Role, _: &'static str) -> Result<Vec<Published>, CatalogError> {
        self.0.borrow_mut().push("catalog".into());
        Ok(vec![Published {
            version: Version::parse("3.0.0").unwrap(),
            prerelease: false,
        }])
    }
}

fn run(tree: &Tree, choice: Choice, view: &dyn CacheView, online: Option<&Failing>) -> UseReport {
    let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    let access = match online {
        Some(source) => Access::Online {
            catalog: source,
            source,
        },
        None => Access::Offline,
    };
    let defaults = HostUserDefaults::new(Limits::DEFAULT);
    use_default(
        Role::Hub,
        &choice,
        &tree.env,
        &HostFiles,
        &defaults,
        view,
        &cache,
        access,
    )
}

fn rendered(report: &UseReport) -> (u8, String, String) {
    let reply = use_reply(
        report,
        &[],
        ReleaseAccess::Online,
        Limits::DEFAULT.lock_wait,
    );
    (
        reply.exit_code,
        String::from_utf8(reply.stdout).unwrap(),
        String::from_utf8(reply.stderr).unwrap(),
    )
}

#[test]
fn an_exact_set_saves_only_that_key_and_a_clear_removes_only_it() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "2.0.0");
    let original = "# mine\n[versions]\nworkspace = \"1.0.0\" # kept\nhub = \"1.0.0\"\n";
    write(&tree.user, original);
    let view = HostVersionCache::new(&HostFiles, Limits::DEFAULT);

    let report = run(&tree, exact("2.0.0"), &view, None);
    assert_eq!(
        rendered(&report),
        (0, "hub default 2.0.0\n".into(), String::new())
    );
    assert_eq!(
        fs::read_to_string(&tree.user).unwrap(),
        original.replace("hub = \"1.0.0\"", "hub = \"2.0.0\"")
    );

    let report = run(&tree, Choice::Clear, &view, None);
    assert_eq!(
        rendered(&report),
        (0, "hub default cleared\n".into(), String::new())
    );
    let cleared = fs::read_to_string(&tree.user).unwrap();
    assert!(
        cleared.contains("workspace = \"1.0.0\" # kept"),
        "{cleared}"
    );
    assert!(!cleared.contains("hub"), "{cleared}");
    assert!(
        tree.env
            .cache_home
            .join("winter/versions/hub/2.0.0")
            .exists()
    );
}

#[test]
fn invalid_required_inputs_stop_before_any_acquisition_and_keep_the_bytes() {
    let _gate = locking();
    for (file, content) in [
        ("user", "[versions]\nhub = 2\n"),
        ("directory", "[versions]\nhub = \"not a version\"\n"),
    ] {
        let tree = tree();
        write(&tree.user, "[versions]\nhub = \"1.0.0\"\n");
        let path = match file {
            "user" => tree.user.clone(),
            _ => tree.env.cwd.join(".winterrc"),
        };
        write(&path, content);
        let user = fs::read(&tree.user).unwrap();
        let source = Failing::default();
        let view = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        for choice in [exact("2.0.0"), Choice::Set(Wanted::Latest), Choice::Clear] {
            let report = run(&tree, choice, &view, Some(&source));
            let (code, stdout, stderr) = rendered(&report);
            assert_eq!(code, 1, "{file}");
            assert!(stdout.is_empty());
            assert!(stderr.starts_with("winter: cannot use hub: "), "{stderr}");
            assert!(stderr.contains(&path.display().to_string()), "{stderr}");
        }
        assert!(source.0.borrow().is_empty(), "{:?}", source.0.borrow());
        assert_eq!(fs::read(&tree.user).unwrap(), user, "{file}");
        assert!(!tree.env.cache_home.exists());
    }
}

#[test]
fn an_installation_failure_keeps_the_previous_default() {
    let _gate = locking();
    let tree = tree();
    write(&tree.user, "[versions]\nhub = \"1.0.0\"\n");
    let before = fs::read(&tree.user).unwrap();
    let source = Failing::default();
    let view = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    for choice in [exact("2.0.0"), Choice::Set(Wanted::Latest)] {
        let report = run(&tree, choice, &view, Some(&source));
        let (code, stdout, stderr) = rendered(&report);
        assert_eq!(code, 1);
        assert!(stdout.is_empty());
        assert!(stderr.starts_with("winter: cannot use hub "), "{stderr}");
        assert!(stderr.contains("no release v"), "{stderr}");
    }
    assert_eq!(
        *source.0.borrow(),
        ["checksum 2.0.0", "catalog", "checksum 3.0.0"]
    );
    assert_eq!(fs::read(&tree.user).unwrap(), before);
}

/// The host cache view, writing `competing` to the user configuration once it holds an entry,
/// as another `use` would between this one's observation and its commit.
struct Competing<'a> {
    cache: HostVersionCache<'a>,
    user: PathBuf,
    competing: &'static str,
}

impl CacheView for Competing<'_> {
    fn versions(
        &self,
        home: &Path,
        role: Role,
        target: &'static str,
    ) -> Result<Vec<Version>, CacheError> {
        self.cache.versions(home, role, target)
    }

    fn inspect(&self, home: &Path, release: &Release) -> Result<Entry, CacheError> {
        self.cache.inspect(home, release)
    }

    fn hold(&self, home: &Path, release: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        let held = self.cache.hold(home, release)?;
        write(&self.user, self.competing);
        Ok(held)
    }
}

#[test]
fn a_competing_edit_keeps_the_newer_choice_and_points_to_the_listing() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "2.0.0");
    write(&tree.user, "[versions]\nhub = \"1.0.0\"\n");
    let newer = "[versions]\nhub = \"1.5.0\"\n";
    let view = Competing {
        cache: HostVersionCache::new(&HostFiles, Limits::DEFAULT),
        user: tree.user.clone(),
        competing: newer,
    };

    let report = run(&tree, exact("2.0.0"), &view, None);

    assert_eq!(
        rendered(&report),
        (
            1,
            String::new(),
            "winter: cannot use hub 2.0.0: hub default changed; inspect `winter list hub` and \
             retry\n"
                .into()
        )
    );
    assert_eq!(fs::read_to_string(&tree.user).unwrap(), newer);
}

/// User defaults whose every store commits with an uncertain directory sync.
struct Unsynced;

impl UserDefaults for Unsynced {
    fn lock(&self, home: &Path, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        Ok(Box::new(UnsyncedHolder(home.join("winter"))))
    }
}

struct UnsyncedHolder(PathBuf);

impl LockedDefaults for UnsyncedHolder {
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError> {
        Ok(None)
    }

    fn store(
        &mut self,
        _: Role,
        _: Option<&Version>,
        _: Option<&Version>,
    ) -> Result<Publication, DefaultError> {
        Ok(Publication::CommittedWithWarning(
            self.0.clone(),
            io::Error::other("sync failed"),
        ))
    }
}

#[test]
fn a_committed_warning_is_reported_beside_the_saved_version() {
    let _gate = locking();
    let tree = tree();
    cache(&tree, "2.0.0");
    let view = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    let report = use_default(
        Role::Hub,
        &exact("2.0.0"),
        &tree.env,
        &HostFiles,
        &Unsynced,
        &view,
        &view,
        Access::Offline,
    );
    let (code, stdout, stderr) = rendered(&report);
    assert_eq!(code, 0, "{stderr}");
    assert_eq!(stdout, "hub default 2.0.0\n");
    assert_eq!(
        stderr,
        format!(
            "winter: {} changed but durability is uncertain: sync failed\n",
            tree.env.config_home.join("winter").display()
        )
    );
}
