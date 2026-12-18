//! `update`: user defaults moved to the latest stable release through the facade, against the
//! host user defaults and version cache in a temporary tree, rendered to its reply.

use super::*;
use std::cell::Cell;
use std::rc::Rc;
use winter_platform::{
    Access, CacheError, CacheView, CatalogError, DefaultError, Entry, HeldEntry, HostFiles,
    HostUserDefaults, HostVersionCache, InstallError, InstallOutcome, Limits, LockedDefaults,
    Published, Release, ReleaseAccess, ReleaseCatalog, ReleaseSource, SourceError, UpdateReport,
    UserDefaults, Version, VersionCache, update_defaults, update_reply,
};
use winter_test_harness::{HOST_TARGET, StandIn, write_cached_component};

const ROLES: [Role; 3] = [Role::Workspace, Role::Hub, Role::Runner];

fn named(role: Role) -> &'static str {
    match role {
        Role::Workspace => "workspace",
        Role::Hub => "hub",
        Role::Runner => "runner",
    }
}

struct Tree {
    _dir: tempfile::TempDir,
    env: DispatchEnv,
    user: PathBuf,
}

fn tree(user: &str) -> Tree {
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
    let user_file = env.config_home.join("winter/config.toml");
    write(&user_file, user);
    Tree {
        _dir: dir,
        env,
        user: user_file,
    }
}

fn write(path: &Path, content: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

fn cache(tree: &Tree, role: Role, version: &str) {
    write_cached_component(
        &tree.env.cache_home,
        named(role),
        version,
        StandIn::Script(""),
    )
    .unwrap();
}

/// Lists one stable release per role, or none, and records each look. `during` runs on each
/// look, as another process would between an observation and its commit.
struct Catalog<'a> {
    latest: [Option<&'static str>; 3],
    seen: RefCell<Vec<Role>>,
    during: Box<dyn Fn(Role) + 'a>,
}

impl<'a> Catalog<'a> {
    fn new(latest: [Option<&'static str>; 3]) -> Self {
        Self {
            latest,
            seen: RefCell::default(),
            during: Box::new(|_| {}),
        }
    }
}

impl ReleaseCatalog for Catalog<'_> {
    fn releases(&self, role: Role, _: &'static str) -> Result<Vec<Published>, CatalogError> {
        self.seen.borrow_mut().push(role);
        (self.during)(role);
        let index = ROLES.iter().position(|r| *r == role).unwrap();
        Ok(self.latest[index]
            .map(|version| Published {
                version: Version::parse(version).unwrap(),
                prerelease: false,
            })
            .into_iter()
            .collect())
    }
}

/// Serves bytes that never match their published checksum, recording each release asked for.
#[derive(Default)]
struct Corrupt(RefCell<Vec<String>>);

impl ReleaseSource for Corrupt {
    fn checksum(&self, release: &Release) -> Result<[u8; 32], SourceError> {
        self.0
            .borrow_mut()
            .push(release.version.as_str().to_owned());
        Ok([0; 32])
    }

    fn download(&self, _: &Release, out: &mut dyn io::Write) -> Result<String, SourceError> {
        out.write_all(b"not the release").unwrap();
        Ok("https://example.invalid/asset".into())
    }
}

fn run(
    tree: &Tree,
    role: Option<Role>,
    check: bool,
    catalog: &Catalog<'_>,
    defaults: &dyn UserDefaults,
) -> UpdateReport {
    let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    let source = Corrupt::default();
    update_defaults(
        role,
        check,
        &tree.env,
        &HostFiles,
        defaults,
        &cache,
        &cache,
        Access::Online {
            catalog,
            source: &source,
        },
    )
}

fn host_defaults() -> HostUserDefaults {
    HostUserDefaults::new(Limits::DEFAULT)
}

fn rendered(report: &UpdateReport) -> (u8, String, String) {
    let reply = update_reply(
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

/// Ports a check must never reach.
struct Untouched;

impl CacheView for Untouched {
    fn versions(&self, _: &Path, _: Role, _: &'static str) -> Result<Vec<Version>, CacheError> {
        panic!("a check lists no cache")
    }
    fn inspect(&self, _: &Path, _: &Release) -> Result<Entry, CacheError> {
        panic!("a check inspects no entry")
    }
    fn hold(&self, _: &Path, _: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
        panic!("a check holds no entry")
    }
}

impl VersionCache for Untouched {
    fn install(
        &self,
        _: &Release,
        _: &Path,
        _: &dyn ReleaseSource,
    ) -> Result<InstallOutcome, InstallError> {
        panic!("a check installs nothing")
    }
}

impl UserDefaults for Untouched {
    fn lock(&self, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        panic!("a check locks nothing")
    }
}

impl ReleaseSource for Untouched {
    fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
        panic!("a check acquires nothing")
    }
    fn download(&self, _: &Release, _: &mut dyn io::Write) -> Result<String, SourceError> {
        panic!("a check acquires nothing")
    }
}

#[test]
fn a_check_reports_every_default_from_metadata_alone() {
    let user = "[versions]\nworkspace = \"1.0.0\"\nhub = \"2.0.0\"\nrunner = \"3.0.0\"\n";
    let tree = tree(user);
    let catalog = Catalog::new([Some("1.1.0"), Some("2.0.0"), Some("2.5.0")]);
    let report = update_defaults(
        None,
        true,
        &tree.env,
        &HostFiles,
        &Untouched,
        &Untouched,
        &Untouched,
        Access::Online {
            catalog: &catalog,
            source: &Untouched,
        },
    );
    assert_eq!(
        rendered(&report),
        (
            0,
            "workspace 1.0.0 -> 1.1.0 available\nhub 2.0.0 latest-stable 2.0.0 up-to-date\n\
             runner 3.0.0 latest-stable 2.5.0 up-to-date\n"
                .into(),
            String::new()
        )
    );
    assert_eq!(fs::read_to_string(&tree.user).unwrap(), user);
}

#[test]
fn an_unset_role_is_skipped_without_discovery() {
    let _gate = locking();
    let tree = tree("");
    let catalog = Catalog::new([Some("1.0.0"); 3]);
    for (role, stdout) in [
        (None, "no defaults configured\n"),
        (Some(Role::Hub), "hub no-default\n"),
    ] {
        let report = run(&tree, role, false, &catalog, &host_defaults());
        assert_eq!(rendered(&report), (0, stdout.into(), String::new()));
    }
    assert!(catalog.seen.borrow().is_empty());

    write(&tree.user, "[versions]\nhub = \"1.0.0\"\n");
    let report = run(&tree, None, false, &catalog, &host_defaults());
    assert_eq!(
        rendered(&report),
        (0, "hub 1.0.0 up-to-date\n".into(), String::new())
    );
    assert_eq!(*catalog.seen.borrow(), [Role::Hub]);
}

#[test]
fn an_unreadable_selection_fails_its_role_before_discovery() {
    let _gate = locking();
    let user = "[versions]\nworkspace = \"1.0.0\"\nhub = \"1.0.0\"\n";
    let tree = tree(user);
    write(
        &tree.env.cwd.join(".winterrc"),
        "[versions]\nhub = \"nonsense\"\n",
    );
    let catalog = Catalog::new([Some("2.0.0"); 3]);
    for check in [true, false] {
        let report = run(&tree, None, check, &catalog, &host_defaults());
        let (code, stdout, stderr) = rendered(&report);
        assert_eq!((code, stdout.as_str()), (1, ""), "{stderr}");
        let lines: Vec<_> = stderr.lines().collect();
        assert_eq!(lines.len(), 2, "runner is skipped: {stderr}");
        for (line, role) in lines.iter().zip(["workspace", "hub"]) {
            let prefix = format!("winter: cannot update {role}: invalid configuration ");
            assert!(line.starts_with(&prefix), "{stderr}");
            assert!(line.contains(".winterrc"), "{stderr}");
        }
    }
    assert!(catalog.seen.borrow().is_empty());
    assert_eq!(fs::read_to_string(&tree.user).unwrap(), user);
}

#[test]
fn a_changed_baseline_fails_the_up_to_date_path() {
    let _gate = locking();
    let tree = tree("[versions]\nhub = \"2.0.0\"\n");
    let newer = "[versions]\nhub = \"2.1.0\"\n";
    let mut catalog = Catalog::new([None, Some("2.0.0"), None]);
    catalog.during = Box::new(|_| write(&tree.user, newer));

    let report = run(&tree, Some(Role::Hub), false, &catalog, &host_defaults());

    assert_eq!(
        rendered(&report),
        (
            1,
            String::new(),
            "winter: cannot update hub: hub default changed; inspect `winter list hub` and \
             retry\n"
                .into()
        )
    );
    assert_eq!(fs::read_to_string(&tree.user).unwrap(), newer);
    assert!(
        !tree
            .env
            .config_home
            .join("winter/config.toml.lock")
            .exists()
    );
}

#[test]
fn a_later_role_never_adopts_a_baseline_changed_after_the_initial_view() {
    let _gate = locking();
    for latest in ["2.0.0", "3.0.0"] {
        let tree = tree("[versions]\nworkspace = \"1.0.0\"\nhub = \"2.0.0\"\n");
        cache(&tree, Role::Hub, "3.0.0");
        let changed = "[versions]\nworkspace = \"1.0.0\"\nhub = \"2.5.0\"\n";
        let mut catalog = Catalog::new([Some("1.0.0"), Some(latest), None]);
        catalog.during = Box::new(|role| {
            if role == Role::Workspace {
                write(&tree.user, changed);
            }
        });

        let report = run(&tree, None, false, &catalog, &host_defaults());

        let (code, stdout, stderr) = rendered(&report);
        assert_eq!(code, 1);
        assert_eq!(stdout, "workspace 1.0.0 up-to-date\n");
        assert!(stderr.contains("hub default changed"), "{stderr}");
        assert_eq!(fs::read_to_string(&tree.user).unwrap(), changed);
    }
}

#[test]
fn a_role_without_a_stable_or_verified_release_keeps_its_default_and_stops_no_other() {
    let _gate = locking();
    let tree = tree("[versions]\nworkspace = \"1.0.0\"\nhub = \"1.0.0\"\nrunner = \"1.0.0\"\n");
    cache(&tree, Role::Runner, "2.0.0");
    // No stable workspace release, and a hub release that fails verification.
    let catalog = Catalog::new([None, Some("2.0.0"), Some("2.0.0")]);

    let report = run(&tree, None, false, &catalog, &host_defaults());

    let (code, stdout, stderr) = rendered(&report);
    assert_eq!(code, 1);
    assert_eq!(stdout, "runner 1.0.0 -> 2.0.0 updated\n");
    let lines: Vec<_> = stderr.lines().collect();
    assert_eq!(lines.len(), 2, "{stderr}");
    assert!(
        lines[0].starts_with("winter: cannot update workspace: no stable workspace release"),
        "{stderr}"
    );
    assert!(
        lines[1].starts_with("winter: cannot update hub 2.0.0: "),
        "{stderr}"
    );
    assert!(lines[1].contains("checksum"), "{stderr}");
    assert_eq!(
        fs::read_to_string(&tree.user).unwrap(),
        "[versions]\nworkspace = \"1.0.0\"\nhub = \"1.0.0\"\nrunner = \"2.0.0\"\n"
    );
}

/// The host defaults, whose `.1`th lock finds another holder.
struct BusyOnce(HostUserDefaults, Cell<usize>, usize);

impl UserDefaults for BusyOnce {
    fn lock(&self, home: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
        self.1.set(self.1.get() + 1);
        if self.1.get() == self.2 {
            return Err(DefaultError::Busy(home.join("winter/config.toml.lock")));
        }
        self.0.lock(home)
    }
}

#[test]
fn a_lock_timeout_leaves_that_default_alone_and_keeps_the_other_commits() {
    let _gate = locking();
    let tree = tree("[versions]\nworkspace = \"1.0.0\"\nhub = \"1.0.0\"\nrunner = \"1.0.0\"\n");
    for role in ROLES {
        cache(&tree, role, "2.0.0");
    }
    let catalog = Catalog::new([Some("2.0.0"); 3]);
    let defaults = BusyOnce(host_defaults(), Cell::new(0), 2);

    let report = run(&tree, None, false, &catalog, &defaults);

    let (code, stdout, stderr) = rendered(&report);
    assert_eq!(code, 1);
    assert_eq!(
        stdout,
        "workspace 1.0.0 -> 2.0.0 updated\nrunner 1.0.0 -> 2.0.0 updated\n"
    );
    assert!(
        stderr.starts_with("winter: cannot update hub 2.0.0: defaults busy: "),
        "{stderr}"
    );
    assert_eq!(
        fs::read_to_string(&tree.user).unwrap(),
        "[versions]\nworkspace = \"2.0.0\"\nhub = \"1.0.0\"\nrunner = \"2.0.0\"\n"
    );
}

/// The host cache view, counting the entries it has handed out: all of them, and those not yet
/// had back.
struct Counting<'a> {
    cache: HostVersionCache<'a>,
    held: Rc<Cell<usize>>,
    taken: Cell<usize>,
}

struct Counted(Box<dyn HeldEntry>, Rc<Cell<usize>>);

impl HeldEntry for Counted {
    fn release(&self) -> &Release {
        self.0.release()
    }
    fn executable(&self) -> &Path {
        self.0.executable()
    }
    fn manifest(&self) -> &dyn ConfigFiles {
        self.0.manifest()
    }
}

impl Drop for Counted {
    fn drop(&mut self) {
        self.1.set(self.1.get() - 1);
    }
}

impl CacheView for Counting<'_> {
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
        let entry = self.cache.hold(home, release)?;
        self.held.set(self.held.get() + 1);
        self.taken.set(self.taken.get() + 1);
        Ok(Box::new(Counted(entry, self.held.clone())))
    }
}

#[test]
fn no_entry_guard_outlives_its_role() {
    let _gate = locking();
    let tree = tree("[versions]\nworkspace = \"1.0.0\"\nhub = \"1.0.0\"\n");
    cache(&tree, Role::Workspace, "2.0.0");
    cache(&tree, Role::Hub, "2.0.0");
    let held = Rc::new(Cell::new(0));
    let view = Counting {
        cache: HostVersionCache::new(&HostFiles, Limits::DEFAULT),
        held: held.clone(),
        taken: Cell::default(),
    };
    let mut catalog = Catalog::new([Some("2.0.0"); 3]);
    let observed = held.clone();
    catalog.during = Box::new(move |_| assert_eq!(observed.get(), 0));

    let report = update_defaults(
        None,
        false,
        &tree.env,
        &HostFiles,
        &host_defaults(),
        &view,
        &view.cache,
        Access::Online {
            catalog: &catalog,
            source: &Corrupt::default(),
        },
    );

    assert_eq!(rendered(&report).0, 0);
    assert_eq!(view.taken.get(), 2, "one guard for each updated role");
    assert_eq!(held.get(), 0);
}
