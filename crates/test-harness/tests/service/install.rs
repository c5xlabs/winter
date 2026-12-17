//! The built launcher installing from loopback fixture release sources into an isolated cache,
//! including what only separate `winter` processes show: concurrent and interrupted installs,
//! the TLS trust and proxy of the transport, offline controls and dispatch, and rehearsal from
//! forks.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use winter_test_harness::{
    ArchiveVariant, CollectionPage, FIXTURE_CA, FixtureConnectProxy, FixtureReleaseSource,
    HOST_TARGET, Hold, Invocation, Observation, OnlineInput, ProxyVariable, ReleaseRow,
    RequestKind, RuntimeFixture, SourceResponse, Termination, TestSignal, build_fixture_archive,
    invoke, online_invocation, start,
};

use winter_platform::{Limits, Role};

use super::refused_entries::Refusal;
use super::{Inputs, args, inputs, isolated};

pub(super) const WORKSPACE: &str = "c5xlabs/winter-workspace";
const FLEET: &str = "c5xlabs/winter-fleet";
const SCRIPT: &[u8] = b"#!/bin/sh\necho \"stand-in workspace $*\"\n";
/// The workspace role rehearsed from `repo`.
fn rehearse(repo: &str) -> OnlineInput<'_> {
    OnlineInput::ReleaseRepo(Role::Workspace, repo)
}

/// A bound on every wait for another process, well inside the invocation timeout.
const PATIENCE: Duration = Duration::from_secs(20);

/// Every file, directory and link under `root` except the fixture cache, with file contents.
type Tree = BTreeMap<PathBuf, Option<Vec<u8>>>;

fn outside_cache(root: &Path) -> Tree {
    fn walk(dir: &Path, skip: &Path, into: &mut Tree) {
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path == skip {
                continue;
            }
            let meta = fs::symlink_metadata(&path).unwrap();
            if meta.is_dir() {
                into.insert(path.clone(), None);
                walk(&path, skip, into);
            } else if meta.is_symlink() {
                let target = fs::read_link(&path).unwrap();
                into.insert(path, Some(target.into_os_string().into_encoded_bytes()));
            } else {
                into.insert(path.clone(), Some(fs::read(&path).unwrap()));
            }
        }
    }
    let mut tree = Tree::new();
    walk(root, &root.join("cache"), &mut tree);
    tree
}

/// The launcher in a fresh tree, with both release bases at its own fixture source.
///
/// Dropping it checks that no launch wrote outside the fixture cache, selection files included.
pub(super) struct Installer {
    input: Inputs,
    pub(super) fixture: RuntimeFixture,
    pub(super) source: FixtureReleaseSource,
    written: RefCell<Tree>,
}

impl Drop for Installer {
    fn drop(&mut self) {
        if !thread::panicking() {
            assert_eq!(
                outside_cache(self.fixture.path()),
                *self.written.borrow(),
                "a launch wrote outside the fixture cache"
            );
        }
    }
}

impl Installer {
    pub(super) fn new() -> Self {
        let fixture = isolated();
        let written = RefCell::new(outside_cache(fixture.path()));
        Self {
            input: inputs(),
            fixture,
            source: FixtureReleaseSource::new().unwrap(),
            written,
        }
    }

    /// Publishes `executable` at `version` in `repo`, running [`SCRIPT`].
    pub(super) fn publish(&self, repo: &str, version: &str, executable: &str) {
        self.publish_as(repo, version, executable, SCRIPT, ArchiveVariant::Valid);
    }

    /// Publishes a stand-in that answers with `label` and its arguments.
    pub(super) fn publish_labelled(
        &self,
        repo: &str,
        version: &str,
        executable: &str,
        label: &str,
    ) {
        let script = format!("#!/bin/sh\necho \"{label} $*\"\n");
        let bytes = script.as_bytes();
        self.publish_as(repo, version, executable, bytes, ArchiveVariant::Valid);
    }

    pub(super) fn publish_as(
        &self,
        repo: &str,
        version: &str,
        executable: &str,
        script: &[u8],
        variant: ArchiveVariant,
    ) {
        let release = build_fixture_archive(executable, HOST_TARGET, script, variant).unwrap();
        self.source.add_asset(
            repo,
            version,
            executable,
            HOST_TARGET,
            release.archive,
            release.checksum,
        );
    }

    /// Lists `versions` as the release collection of `repo`, on one page. A listed version has
    /// assets to fetch only once published.
    fn list(&self, repo: &str, versions: &[&str]) {
        let rows: Vec<_> = versions
            .iter()
            .map(|version| release_row(repo, version))
            .collect();
        self.source
            .set_collection(repo, vec![CollectionPage::rows(&rows)]);
    }

    /// An online launch against the fixture source with `inputs`.
    pub(super) fn call(&self, arguments: &[&str], inputs: &[OnlineInput]) -> Invocation {
        let mut call = self.online(&self.input.cli, inputs);
        call.args = args(arguments);
        call
    }

    pub(super) fn online(
        &self,
        executable: impl Into<PathBuf>,
        inputs: &[OnlineInput],
    ) -> Invocation {
        let mut call = online_invocation(&self.fixture, executable, &self.source, inputs);
        call.timeout = PATIENCE + Duration::from_secs(10);
        call
    }

    /// Runs `command` as a shell would, with the built launcher first on `PATH` as `winter`.
    pub(super) fn shell(&self, command: &str, inputs: &[OnlineInput]) -> Observation {
        let bin = self.fixture.path().join("bin");
        let launcher = bin.join("winter");
        if !launcher.exists() {
            symlink(&self.input.cli, launcher).unwrap();
            *self.written.borrow_mut() = outside_cache(self.fixture.path());
        }
        let mut call = self.online("/bin/sh", inputs);
        call.args = args(&["-c", command]);
        let path = format!("{}:/usr/bin:/bin", bin.display());
        call.env.insert("PATH".into(), path.into());
        invoke(call).unwrap()
    }

    pub(super) fn run(&self, arguments: &[&str], inputs: &[OnlineInput]) -> Observation {
        invoke(self.call(arguments, inputs)).unwrap()
    }

    /// Runs the launcher and checks its whole stdout and exit code; returns its stderr.
    pub(super) fn expect(&self, arguments: &[&str], code: i32, stdout: &str) -> String {
        self.expect_with(&[], arguments, code, stdout)
    }

    /// [`expect`](Self::expect) with `inputs` added to the launcher's environment.
    pub(super) fn expect_with(
        &self,
        inputs: &[OnlineInput],
        arguments: &[&str],
        code: i32,
        stdout: &str,
    ) -> String {
        observed(&self.run(arguments, inputs), arguments, code, stdout)
    }

    /// [`expect`](Self::expect) with `home`, a cache home in the fixture tree, as `XDG_CACHE_HOME`.
    pub(super) fn expect_in(
        &self,
        home: &Path,
        arguments: &[&str],
        code: i32,
        stdout: &str,
    ) -> String {
        assert!(home.starts_with(self.fixture.path()), "{}", home.display());
        let mut call = self.call(arguments, &[]);
        call.env.insert("XDG_CACHE_HOME".into(), home.into());
        observed(&invoke(call).unwrap(), arguments, code, stdout)
    }

    /// Writes a file of the tree outside the cache, which the drop check then expects.
    pub(super) fn write(&self, name: &str, content: &str) -> PathBuf {
        let file = self.fixture.path().join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, content).unwrap();
        *self.written.borrow_mut() = outside_cache(self.fixture.path());
        file
    }

    pub(super) fn cache(&self) -> PathBuf {
        self.fixture.path().join("cache")
    }

    /// The cache home a rehearsal from `repo` installs into and reports.
    pub(super) fn fork_home(&self, repo: &str) -> PathBuf {
        self.cache().join("winter/rehearsals").join(repo)
    }

    /// The directory of a role's version in the cache at `home`.
    pub(super) fn version_dir(home: &Path, role: &str, version: &str) -> PathBuf {
        home.join("winter/versions").join(role).join(version)
    }
}

/// Checks an observation's whole stdout and exit code; returns its stderr.
fn observed(result: &Observation, arguments: &[&str], code: i32, stdout: &str) -> String {
    let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
    assert_eq!(
        result.termination,
        Termination::Code(code),
        "{arguments:?}: {stderr}"
    );
    assert_eq!(
        String::from_utf8_lossy(&result.stdout),
        stdout,
        "{arguments:?}: {stderr}"
    );
    stderr
}

fn archive_path(repo: &str, version: &str, executable: &str) -> String {
    format!("/{repo}/releases/download/v{version}/{executable}-{HOST_TARGET}.tar.xz")
}

fn checksum_path(repo: &str, version: &str, executable: &str) -> String {
    format!("{}.sha256", archive_path(repo, version, executable))
}

/// The sorted names in `dir`, or none when it is absent.
fn listing(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = match fs::read_dir(dir) {
        Ok(entries) => entries
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect(),
        Err(_) => Vec::new(),
    };
    names.sort();
    names
}

/// One published entry and its persistent lock, nothing else.
fn one_entry() -> Vec<String> {
    vec![HOST_TARGET.to_owned(), format!("{HOST_TARGET}.lock")]
}

/// A loopback base nothing listens on.
fn closed_base() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    format!("http://{address}")
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let started = Instant::now();
    while !done() {
        assert!(started.elapsed() < PATIENCE, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

#[test]
fn a_named_release_is_fetched_once_and_then_dispatched() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "0.1.0-rc.1", "winter-workspace");
    let named = ["install", "workspace", "0.1.0-rc.1"];

    let stderr = installer.expect(&named, 0, "workspace 0.1.0-rc.1 fetched\n");
    assert!(stderr.is_empty(), "{stderr}");
    let requests = installer.source.requests();
    assert_eq!(requests.len(), 2, "{requests:?}");
    let agent = format!("winter/{}", installer.input.version);
    for request in &requests {
        assert!(
            request.headers.iter().any(|(name, value)| {
                name.eq_ignore_ascii_case("user-agent") && *value == agent
            }),
            "{request:?}"
        );
    }

    let stderr = installer.expect(&named, 0, "workspace 0.1.0-rc.1 already-present\n");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(installer.source.requests().len(), 2);

    installer.write("cwd/.winterrc", "[versions]\nworkspace = \"0.1.0-rc.1\"\n");
    installer.expect(&["workspace", "hello"], 0, "stand-in workspace hello\n");
}

/// Offline, the uncached dispatch names the install to run with release access. Run once
/// offline mode is disabled, it populates the cache dispatch searched, whatever override is
/// exported, and the next offline dispatch runs that official build.
#[test]
fn the_command_an_uncached_dispatch_names_makes_it_run() {
    const VARIABLE: &str = "WINTER_WORKSPACE_RELEASE_REPO";
    for value in [
        None,
        Some("example/workspace-fork"),
        Some(""),
        Some("not a repository"),
    ] {
        let installer = Installer::new();
        installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
        installer.publish_labelled(
            "example/workspace-fork",
            "1.0.0",
            "winter-workspace",
            "fork",
        );
        installer.write("cwd/.winterrc", "[versions]\nworkspace = \"1.0.0\"\n");
        let inputs: Vec<OnlineInput> = value
            .map(|v| OnlineInput::ReleaseRepo(Role::Workspace, v))
            .into_iter()
            .collect();
        let offline: Vec<OnlineInput> = inputs
            .iter()
            .copied()
            .chain([OnlineInput::Offline("1")])
            .collect();
        let dispatch = ["workspace", "hello"];

        let stderr = installer.expect_with(&offline, &dispatch, 127, "");
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines.len(), 2, "{stderr}");
        let expected = Installer::version_dir(&installer.cache(), "workspace", "1.0.0");
        assert!(
            lines[0].ends_with(&format!(
                "; expected {}",
                expected.join(HOST_TARGET).display()
            )),
            "{stderr}"
        );
        let command = lines[1]
            .strip_prefix("winter: run `")
            .and_then(|line| line.strip_suffix("` without --offline or WINTER_OFFLINE to fetch it"))
            .unwrap_or_else(|| panic!("{stderr}"));
        let unset = value.map_or_else(String::new, |_| format!("env -u {VARIABLE} "));
        assert_eq!(command, format!("{unset}winter install workspace 1.0.0"));
        if let Some(value) = value.filter(|value| !value.is_empty()) {
            assert!(!stderr.contains(value), "{stderr}");
        }
        assert!(installer.source.requests().is_empty());

        let result = installer.shell(command, &inputs);
        let stderr = String::from_utf8_lossy(&result.stderr);
        assert_eq!(result.termination, Termination::Code(0), "{stderr}");
        assert_eq!(result.stdout, b"workspace 1.0.0 fetched\n", "{stderr}");
        let requests = installer.source.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        for request in &requests {
            assert!(request.path.contains(WORKSPACE), "{request:?}");
        }
        let rehearsals = installer.fixture.path().join("cache/winter/rehearsals");
        assert!(!rehearsals.exists(), "{value:?}");

        installer.expect_with(&offline, &dispatch, 0, "stand-in workspace hello\n");
        assert_eq!(installer.source.requests().len(), 2);
    }
}

#[test]
fn a_rehearsed_release_is_fetched_from_the_fork() {
    let installer = Installer::new();
    installer.publish("example/workspace-fork", "1.0.0", "winter-workspace");

    let stderr = installer.expect_with(
        &[OnlineInput::ReleaseRepo(
            Role::Workspace,
            "example/workspace-fork",
        )],
        &["install", "workspace", "1.0.0"],
        0,
        "workspace 1.0.0 fetched\n",
    );

    assert!(
        stderr.starts_with("winter: workspace rehearsal from example/workspace-fork; "),
        "{stderr}"
    );
}

#[test]
fn an_unknown_version_exits_one() {
    let installer = Installer::new();
    let stderr = installer.expect(
        &["install", "workspace", "9.9.9"],
        1,
        "workspace 9.9.9 failed\n",
    );
    assert_eq!(
        stderr,
        format!("winter: cannot install workspace 9.9.9: no release v9.9.9 in {WORKSPACE}\n")
    );
}

#[test]
fn every_selected_release_is_fetched_past_a_failing_one() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    installer.publish(FLEET, "3.0.0", "winter-runner");
    let selections = [
        ("cwd/.winter/config.toml", "workspace = \"1.0.0\""),
        ("cwd/.winterrc", "hub = \"2.0.0\""),
        ("config/winter/config.toml", "runner = \"3.0.0\""),
    ]
    .map(|(name, selection)| {
        let content = format!("# kept as written\n[versions]\n{selection}\n");
        (installer.write(name, &content), content)
    });

    let stderr = installer.expect(
        &["install"],
        1,
        "workspace 1.0.0 fetched\nhub 2.0.0 failed\nrunner 3.0.0 fetched\n",
    );

    assert_eq!(
        stderr,
        format!("winter: cannot install hub 2.0.0: no release v2.0.0 in {FLEET}\n")
    );
    for (file, content) in selections {
        assert_eq!(fs::read_to_string(&file).unwrap(), content, "{file:?}");
    }
}

#[test]
fn no_selection_names_the_searched_files_and_requests_nothing() {
    let installer = Installer::new();
    let file = installer.write("cwd/.winterrc", "[versions]\n");

    let stderr = installer.expect(&["install"], 1, "");

    assert!(
        stderr.starts_with("winter: cannot install: no version is selected; searched:\n"),
        "{stderr}"
    );
    for searched in ["cwd/.winterrc", "config/winter/config.toml"] {
        let line = format!(
            "\n  {}\n",
            installer.fixture.path().join(searched).display()
        );
        assert!(stderr.contains(&line), "{searched}: {stderr}");
    }
    assert!(installer.source.requests().is_empty());
    assert_eq!(fs::read_to_string(file).unwrap(), "[versions]\n");
}

#[test]
fn concurrent_installs_of_one_missing_release_download_it_once() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let archive = archive_path(WORKSPACE, "1.0.0", "winter-workspace");
    let hold = Hold::new(PATIENCE);
    let held = SourceResponse::Hold(hold.clone(), Box::new(SourceResponse::Normal));
    installer.source.set_responses(&archive, vec![held]);
    let named = ["install", "workspace", "1.0.0"];

    let running: Vec<_> = (0..8)
        .map(|_| start(installer.call(&named, &[])).unwrap())
        .collect();
    assert!(hold.wait_for_arrival(PATIENCE));
    let checksum = checksum_path(WORKSPACE, "1.0.0", "winter-workspace");
    wait_until("every install past its checksum", || {
        installer.source.count(&checksum) == 8
    });
    thread::sleep(Duration::from_millis(300));
    // Every process is past its checksum and none has finished or begun another download, so the
    // seven others are waiting on the lock the downloading process holds.
    let mut running = running;
    if let Some(early) = running.iter().position(|run| run.has_exited().unwrap()) {
        let result = running.swap_remove(early).finish().unwrap();
        panic!(
            "an install finished early: {:?}: {}",
            result.termination,
            String::from_utf8_lossy(&result.stderr)
        );
    }
    assert_eq!(installer.source.count(&archive), 1);
    hold.release();

    let mut replies: Vec<String> = running
        .into_iter()
        .map(|running| {
            let result = running.finish().unwrap();
            let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
            assert_eq!(result.termination, Termination::Code(0), "{stderr}");
            assert!(stderr.is_empty(), "{stderr}");
            String::from_utf8(result.stdout).unwrap()
        })
        .collect();
    replies.sort();
    let mut expected = vec!["workspace 1.0.0 already-present\n".to_owned(); 7];
    expected.push("workspace 1.0.0 fetched\n".to_owned());
    assert_eq!(replies, expected);
    assert_eq!(installer.source.count(&archive), 1);
    let dir = Installer::version_dir(&installer.cache(), "workspace", "1.0.0");
    assert_eq!(listing(&dir), one_entry());
}

#[test]
fn a_signal_during_a_stalled_download_leaves_no_entry_and_the_next_install_fetches() {
    for (signal, number) in [
        (TestSignal::Interrupt, libc::SIGINT),
        (TestSignal::Terminate, libc::SIGTERM),
        (TestSignal::Kill, libc::SIGKILL),
    ] {
        let installer = Installer::new();
        installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
        let archive = archive_path(WORKSPACE, "1.0.0", "winter-workspace");
        let stall = SourceResponse::Stall(PATIENCE);
        installer.source.set_responses(&archive, vec![stall]);
        let named = ["install", "workspace", "1.0.0"];

        let mut running = start(installer.call(&named, &[])).unwrap();
        wait_until("the stalled download", || {
            installer.source.count(&archive) == 1
        });
        running.signal(signal).unwrap();
        let result = running.finish().unwrap();
        assert_eq!(
            result.termination,
            Termination::Signal(number),
            "{signal:?}"
        );

        let dir = Installer::version_dir(&installer.cache(), "workspace", "1.0.0");
        let left = listing(&dir);
        assert!(
            !left.contains(&HOST_TARGET.to_owned()),
            "{signal:?}: {left:?}"
        );
        assert!(
            left.iter().any(|name| name.starts_with(".staging-")),
            "{signal:?}: {left:?}"
        );
        assert!(left.contains(&format!("{HOST_TARGET}.lock")), "{left:?}");

        // The lock file the dead process left is free. Were it held, the install would poll it
        // for the whole lock wait and fail; it finishes far inside that wait instead.
        let started = Instant::now();
        installer.expect(&named, 0, "workspace 1.0.0 fetched\n");
        assert!(
            started.elapsed() < Limits::DEFAULT.lock_wait / 10,
            "{signal:?}"
        );
        assert_eq!(listing(&dir), one_entry(), "{signal:?}");
        assert_eq!(installer.source.count(&archive), 2, "{signal:?}");
    }
}

#[test]
fn a_waiting_install_fetches_the_release_itself_when_the_held_download_arrives_corrupted() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let archive = archive_path(WORKSPACE, "1.0.0", "winter-workspace");
    let hold = Hold::new(PATIENCE);
    let corrupted = SourceResponse::Hold(hold.clone(), Box::new(SourceResponse::Corrupt));
    installer.source.set_responses(&archive, vec![corrupted]);
    let named = ["install", "workspace", "1.0.0"];

    let first = start(installer.call(&named, &[])).unwrap();
    assert!(hold.wait_for_arrival(PATIENCE));
    let second = start(installer.call(&named, &[])).unwrap();
    let checksum = checksum_path(WORKSPACE, "1.0.0", "winter-workspace");
    wait_until("the second install past its checksum", || {
        installer.source.count(&checksum) == 2
    });
    thread::sleep(Duration::from_millis(300));
    // Past its checksum, still running and with no download of its own: it waits on the lock.
    assert!(!second.has_exited().unwrap());
    assert_eq!(installer.source.count(&archive), 1);
    hold.release();

    let stderr = observed(
        &first.finish().unwrap(),
        &named,
        1,
        "workspace 1.0.0 failed\n",
    );
    assert!(
        stderr.starts_with("winter: cannot install workspace 1.0.0: "),
        "{stderr}"
    );
    let stderr = observed(
        &second.finish().unwrap(),
        &named,
        0,
        "workspace 1.0.0 fetched\n",
    );
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(installer.source.count(&archive), 2);
    let dir = Installer::version_dir(&installer.cache(), "workspace", "1.0.0");
    assert_eq!(listing(&dir), one_entry());
}

#[test]
fn https_is_trusted_only_through_the_named_authority() {
    let named = ["install", "workspace", "1.0.0"];
    let failed = "workspace 1.0.0 failed\n";
    let network = "winter: cannot install workspace 1.0.0: network failure for https://127.0.0.1:";

    // Trusted and reached through one redirect.
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let ca = installer.write("trust/ca.pem", std::str::from_utf8(FIXTURE_CA).unwrap());
    let archive = archive_path(WORKSPACE, "1.0.0", "winter-workspace");
    let https = installer.source.https_base.clone();
    let moved = SourceResponse::Redirect(format!("{https}{archive}"));
    installer.source.set_responses(&archive, vec![moved]);
    let trusted = [OnlineInput::Base(&https), OnlineInput::SslCertFile(&ca)];
    let stderr = installer.expect_with(&trusted, &named, 0, "workspace 1.0.0 fetched\n");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(installer.source.count(&archive), 2);

    // Without the authority, the host store does not trust the fixture.
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let https = installer.source.https_base.clone();
    let untrusted = [OnlineInput::Base(&https)];
    let stderr = installer.expect_with(&untrusted, &named, 1, failed);
    assert!(stderr.starts_with(network), "{stderr}");
    assert!(listing(&installer.cache()).is_empty());

    // An empty store leaves plain loopback HTTP working and fails HTTPS.
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    installer.publish(WORKSPACE, "2.0.0", "winter-workspace");
    let empty = installer.write("trust/empty.pem", "");
    let empty = OnlineInput::SslCertFile(&empty);
    installer.expect_with(&[empty], &named, 0, "workspace 1.0.0 fetched\n");
    let https = installer.source.https_base.clone();
    let stderr = installer.expect_with(
        &[empty, OnlineInput::Base(&https)],
        &["install", "workspace", "2.0.0"],
        1,
        "workspace 2.0.0 failed\n",
    );
    assert!(
        stderr.starts_with(&network.replace("1.0.0", "2.0.0")),
        "{stderr}"
    );
    let root = Installer::version_dir(&installer.cache(), "workspace", "2.0.0");
    assert!(!root.exists());
}

#[test]
fn a_trusted_https_redirect_to_loopback_http_is_refused() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let target = FixtureReleaseSource::new().unwrap();
    let release = build_fixture_archive(
        "winter-workspace",
        HOST_TARGET,
        SCRIPT,
        ArchiveVariant::Valid,
    )
    .unwrap();
    target.add_asset(
        WORKSPACE,
        "1.0.0",
        "winter-workspace",
        HOST_TARGET,
        release.archive,
        release.checksum,
    );
    let ca = installer.write("trust/ca.pem", std::str::from_utf8(FIXTURE_CA).unwrap());
    let archive = archive_path(WORKSPACE, "1.0.0", "winter-workspace");
    let refused = format!("{}{archive}", target.http_base);
    let downgrade = SourceResponse::Redirect(refused.clone());
    installer.source.set_responses(&archive, vec![downgrade]);
    let https = installer.source.https_base.clone();

    let stderr = installer.expect_with(
        &[OnlineInput::Base(&https), OnlineInput::SslCertFile(&ca)],
        &["install", "workspace", "1.0.0"],
        1,
        "workspace 1.0.0 failed\n",
    );

    assert_eq!(
        stderr,
        format!(
            "winter: cannot install workspace 1.0.0: network failure for {https}{archive}: \
             redirect to non-HTTPS {refused} refused\n"
        )
    );
    assert!(target.requests().is_empty());
    let dir = Installer::version_dir(&installer.cache(), "workspace", "1.0.0");
    assert!(!listing(&dir).contains(&HOST_TARGET.to_owned()));
}

#[test]
fn only_https_proxy_tunnels_and_no_proxy_bypasses_it() {
    use ProxyVariable::{All, Http, Https};
    for (variable, no_proxy, tunnelled) in [
        (Https, None, true),
        (Https, Some("127.0.0.1"), false),
        (All, None, false),
        (Http, None, false),
    ] {
        let installer = Installer::new();
        installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
        let address = installer.source.http_base["http://".len()..]
            .parse()
            .unwrap();
        let proxy = FixtureConnectProxy::new(vec![address]).unwrap();
        let url = format!("http://{}", proxy.address);
        let inputs: Vec<OnlineInput> = [OnlineInput::Proxy(variable, &url)]
            .into_iter()
            .chain(no_proxy.map(OnlineInput::NoProxy))
            .collect();
        let case = (variable, no_proxy);

        installer.expect_with(
            &inputs,
            &["install", "workspace", "1.0.0"],
            0,
            "workspace 1.0.0 fetched\n",
        );

        let authorities = proxy.authorities();
        if tunnelled {
            assert_eq!(
                authorities.len(),
                installer.source.requests().len(),
                "{case:?}"
            );
            assert!(
                authorities
                    .iter()
                    .all(|authority| *authority == address.to_string()),
                "{case:?}: {authorities:?}"
            );
        } else {
            assert!(authorities.is_empty(), "{case:?}: {authorities:?}");
        }
    }
}

#[test]
fn a_present_release_needs_no_reachable_source() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let named = ["install", "workspace", "1.0.0"];
    installer.expect(&named, 0, "workspace 1.0.0 fetched\n");
    let requests = installer.source.requests().len();
    let closed = closed_base();
    let offline = [OnlineInput::Base(&closed)];

    let stderr = installer.expect_with(&offline, &named, 0, "workspace 1.0.0 already-present\n");
    assert!(stderr.is_empty(), "{stderr}");
    installer.write("cwd/.winterrc", "[versions]\nworkspace = \"1.0.0\"\n");
    installer.expect_with(&offline, &["workspace", "hi"], 0, "stand-in workspace hi\n");
    assert_eq!(installer.source.requests().len(), requests);
}

#[test]
fn an_entry_dispatch_refuses_fails_its_install_without_a_request() {
    for refusal in Refusal::ALL {
        let installer = Installer::new();
        installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
        let aside = installer.cache().join("aside");
        let program = &installer.input.process_fixture;
        let entry = refusal.plant(&installer.cache(), &aside, "workspace", program);

        let named = ["install", "workspace", "1.0.0"];
        let stderr = installer.expect(&named, 1, "workspace 1.0.0 failed\n");

        assert!(
            stderr.contains(entry.to_str().unwrap()),
            "{refusal:?}: {stderr}"
        );
        assert!(stderr.contains(refusal.cause()), "{refusal:?}: {stderr}");
        assert!(installer.source.requests().is_empty(), "{refusal:?}");
    }
}

#[test]
fn forks_at_the_official_version_keep_their_own_entries() {
    const VERSION: &str = "2.0.0-rc.1";
    const FIRST: &str = "example-a/winter-workspace";
    const SECOND: &str = "example-b/winter-workspace";
    let installer = Installer::new();
    for (repo, label) in [
        (WORKSPACE, "official"),
        (FIRST, "first fork"),
        (SECOND, "second fork"),
    ] {
        installer.publish_labelled(repo, VERSION, "winter-workspace", label);
    }
    let named = ["install", "workspace", VERSION];
    let fetched = format!("workspace {VERSION} fetched\n");
    let rehearsal = |repo: &str| {
        format!(
            "winter: workspace rehearsal from {repo}; XDG_CACHE_HOME={}\n",
            installer.fork_home(repo).display()
        )
    };

    let stderr = installer.expect_with(&[rehearse(FIRST)], &named, 0, &fetched);
    assert_eq!(stderr, rehearsal(FIRST));
    let stderr = installer.expect(&named, 0, &fetched);
    assert!(stderr.is_empty(), "{stderr}");
    let stderr = installer.expect_with(&[rehearse(SECOND)], &named, 0, &fetched);
    assert_eq!(stderr, rehearsal(SECOND));
    for repo in [WORKSPACE, FIRST, SECOND] {
        let archive = archive_path(repo, VERSION, "winter-workspace");
        assert_eq!(installer.source.count(&archive), 1, "{repo}");
    }

    installer.write(
        "cwd/.winterrc",
        &format!("[versions]\nworkspace = \"{VERSION}\"\n"),
    );
    let dispatch = ["workspace", "hi"];
    for (repo, label) in [(FIRST, "first fork"), (SECOND, "second fork")] {
        let home = installer.fork_home(repo);
        installer.expect_in(&home, &dispatch, 0, &format!("{label} hi\n"));
    }
    installer.expect_with(&[rehearse(FIRST)], &dispatch, 0, "official hi\n");

    let closed = closed_base();
    let offline = [OnlineInput::Base(&closed), rehearse(FIRST)];
    let stderr = installer.expect_with(
        &offline,
        &named,
        0,
        &format!("workspace {VERSION} already-present\n"),
    );
    assert_eq!(stderr, rehearsal(FIRST));
}

#[test]
fn each_role_is_rehearsed_from_its_own_repository() {
    const WORKSPACE_FORK: &str = "example/workspace-fork";
    const FLEET_FORK: &str = "example/fleet-fork";
    let installer = Installer::new();
    let roles = [
        (
            "workspace",
            "1.0.0",
            "winter-workspace",
            WORKSPACE,
            WORKSPACE_FORK,
        ),
        ("hub", "2.0.0", "winter-hub", FLEET, FLEET_FORK),
        ("runner", "3.0.0", "winter-runner", FLEET, FLEET_FORK),
    ];
    for (role, version, executable, official, fork) in roles {
        installer.publish_labelled(official, version, executable, &format!("official {role}"));
        installer.publish_labelled(fork, version, executable, &format!("fork {role}"));
    }
    let all = [
        OnlineInput::ReleaseRepo(Role::Workspace, WORKSPACE_FORK),
        OnlineInput::ReleaseRepo(Role::Hub, FLEET_FORK),
        OnlineInput::ReleaseRepo(Role::Runner, FLEET_FORK),
    ];

    for (role, version, executable, official, fork) in roles {
        let stderr = installer.expect_with(
            &all,
            &["install", role, version],
            0,
            &format!("{role} {version} fetched\n"),
        );
        assert_eq!(
            stderr,
            format!(
                "winter: {role} rehearsal from {fork}; XDG_CACHE_HOME={}\n",
                installer.fork_home(fork).display()
            )
        );
        assert_eq!(
            installer
                .source
                .count(&archive_path(fork, version, executable)),
            1
        );
        assert_eq!(
            installer
                .source
                .count(&archive_path(official, version, executable)),
            0
        );
    }
    for request in installer.source.requests() {
        assert!(request.path.starts_with("/example/"), "{request:?}");
    }

    installer.write(
        "cwd/.winterrc",
        "[versions]\nworkspace = \"1.0.0\"\nhub = \"2.0.0\"\nrunner = \"3.0.0\"\n",
    );
    for (role, _, _, _, fork) in roles {
        let home = installer.fork_home(fork);
        installer.expect_in(&home, &[role, "hi"], 0, &format!("fork {role} hi\n"));
    }

    let stderr = installer.expect_with(
        &all[1..2],
        &["install", "runner", "3.0.0"],
        0,
        "runner 3.0.0 fetched\n",
    );
    assert!(stderr.is_empty(), "{stderr}");
    let official = archive_path(FLEET, "3.0.0", "winter-runner");
    assert_eq!(installer.source.count(&official), 1);
    installer.expect(&["runner", "hi"], 0, "official runner hi\n");
}

#[test]
fn a_failed_fork_install_never_falls_back_to_the_official_entry() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let named = ["install", "workspace", "1.0.0"];
    installer.expect(&named, 0, "workspace 1.0.0 fetched\n");
    let official = Installer::version_dir(&installer.cache(), "workspace", "1.0.0");
    let before = listing(&official.join(HOST_TARGET));

    let elsewhere = build_fixture_archive(
        "winter-workspace",
        "elsewhere-unknown-target",
        SCRIPT,
        ArchiveVariant::Valid,
    )
    .unwrap();
    installer.source.add_asset(
        "example/no-target",
        "1.0.0",
        "winter-workspace",
        "elsewhere-unknown-target",
        elsewhere.archive,
        elsewhere.checksum,
    );
    installer.publish("example/corrupt", "1.0.0", "winter-workspace");
    let corrupt = archive_path("example/corrupt", "1.0.0", "winter-workspace");
    installer
        .source
        .set_responses(&corrupt, vec![SourceResponse::Corrupt]);

    for fork in ["example/missing", "example/no-target", "example/corrupt"] {
        let seen = installer.source.requests().len();
        let stderr =
            installer.expect_with(&[rehearse(fork)], &named, 1, "workspace 1.0.0 failed\n");
        assert!(
            stderr.starts_with(&format!("winter: workspace rehearsal from {fork}; ")),
            "{stderr}"
        );
        let dir = Installer::version_dir(&installer.fork_home(fork), "workspace", "1.0.0");
        let left = listing(&dir);
        assert!(
            left.iter()
                .all(|name| *name == format!("{HOST_TARGET}.lock")),
            "{fork}: {left:?}"
        );
        for request in &installer.source.requests()[seen..] {
            assert!(request.path.contains(fork), "{fork}: {request:?}");
        }
    }
    assert_eq!(installer.source.count(&corrupt), 1);
    assert_eq!(listing(&official.join(HOST_TARGET)), before);

    // An unusable override fails before the cache is read, naming only the variable.
    let secret = "not-a-repository secret-7f3e";
    let seen = installer.source.requests().len();
    let cache = outside_cache(&installer.cache());
    let stderr = installer.expect_with(&[rehearse(secret)], &named, 1, "workspace 1.0.0 failed\n");
    assert_eq!(
        stderr,
        "winter: cannot install workspace 1.0.0: WINTER_WORKSPACE_RELEASE_REPO must be owner/repo\n"
    );
    assert_eq!(installer.source.requests().len(), seen);
    assert_eq!(outside_cache(&installer.cache()), cache);
}

/// Runs `arguments` under one offline `control`: the flag, the variable, or both.
fn offline_call(
    installer: &Installer,
    control: (bool, bool),
    arguments: &[&str],
    inputs: &[OnlineInput],
) -> Observation {
    let (flag, variable) = control;
    let spelled: Vec<&str> = flag
        .then_some("--offline")
        .into_iter()
        .chain(arguments.iter().copied())
        .collect();
    let inputs: Vec<OnlineInput> = inputs
        .iter()
        .copied()
        .chain(variable.then_some(OnlineInput::Offline("1")))
        .collect();
    installer.run(&spelled, &inputs)
}

/// The line an offline miss of `role` `version` gains.
fn offline_miss(role: &str, version: &str) -> String {
    format!(
        "winter: cannot install {role} {version}: v{version} is not cached and release access is \
         offline\nwinter: run `winter install {role} {version}` without --offline or \
         WINTER_OFFLINE to fetch it\n"
    )
}

#[test]
fn each_offline_control_makes_no_proxy_api_or_asset_request() {
    let controls = [(true, false), (false, true), (true, true)];
    for control in controls {
        let installer = Installer::new();
        installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
        installer.publish(FLEET, "2.0.0", "winter-hub");
        let address = installer.source.http_base["http://".len()..]
            .parse()
            .unwrap();
        let proxy = FixtureConnectProxy::new(vec![address]).unwrap();
        let url = format!("http://{}", proxy.address);
        let inputs = [OnlineInput::Proxy(ProxyVariable::Https, &url)];
        // Online, the same inputs reach the source through the proxy.
        let named = ["install", "workspace", "1.0.0"];
        installer.expect_with(&inputs, &named, 0, "workspace 1.0.0 fetched\n");
        let requests = installer.source.requests().len();
        let tunnels = proxy.authorities().len();
        assert!(requests > 0 && tunnels > 0, "{control:?}");
        let selection = installer.write(
            "cwd/.winterrc",
            "[versions]\nworkspace = \"1.0.0\"\nhub = \"2.0.0\"\n",
        );
        let hub = Installer::version_dir(&installer.cache(), "hub", "2.0.0");
        let unchanged = || {
            assert_eq!(installer.source.requests().len(), requests, "{control:?}");
            assert_eq!(proxy.authorities().len(), tunnels, "{control:?}");
            assert!(!hub.exists(), "{control:?}: staged {}", hub.display());
        };

        let cached = offline_call(&installer, control, &named, &inputs);
        let stderr = observed(&cached, &named, 0, "workspace 1.0.0 already-present\n");
        assert!(stderr.is_empty(), "{stderr}");
        let dispatch = offline_call(&installer, control, &["workspace", "hi"], &inputs);
        observed(&dispatch, &named, 0, "stand-in workspace hi\n");
        unchanged();

        let missing = ["install", "hub", "2.0.0"];
        let result = offline_call(&installer, control, &missing, &inputs);
        let stderr = observed(&result, &missing, 1, "hub 2.0.0 failed\n");
        assert_eq!(stderr, offline_miss("hub", "2.0.0"));
        unchanged();

        let result = offline_call(&installer, control, &["install"], &inputs);
        let stdout = "workspace 1.0.0 already-present\nhub 2.0.0 failed\n";
        let stderr = observed(&result, &["install"], 1, stdout);
        assert_eq!(stderr, offline_miss("hub", "2.0.0"));
        unchanged();

        let result = offline_call(&installer, control, &["hub"], &inputs);
        let stderr = observed(&result, &["hub"], 127, "");
        assert!(
            stderr.contains("`winter install hub 2.0.0` without --offline or WINTER_OFFLINE"),
            "{stderr}"
        );
        unchanged();
        assert_eq!(
            fs::read_to_string(&selection).unwrap(),
            "[versions]\nworkspace = \"1.0.0\"\nhub = \"2.0.0\"\n"
        );
    }
}

#[test]
fn an_invalid_offline_setting_starts_no_request() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    installer.write("cwd/.winterrc", "[versions]\nworkspace = \"1.0.0\"\n");
    for value in ["yes", "2", "01"] {
        for arguments in [
            &["install", "workspace", "1.0.0"][..],
            &["install"],
            &["workspace"],
        ] {
            let stderr = installer.expect_with(&[OnlineInput::Offline(value)], arguments, 2, "");
            assert_eq!(stderr, "winter: invalid WINTER_OFFLINE; use 0 or 1\n");
        }
    }
    assert!(installer.source.requests().is_empty());
    assert!(!installer.cache().join("winter").exists());
    // Empty and 0 leave access online; the flag overrides an invalid value.
    for value in ["", "0"] {
        let named = ["install", "workspace", "1.0.0"];
        installer.expect_with(
            &[OnlineInput::Offline(value)],
            &named,
            0,
            &format!(
                "workspace 1.0.0 {}\n",
                if value.is_empty() {
                    "fetched"
                } else {
                    "already-present"
                }
            ),
        );
    }
    let named = ["--offline", "install", "workspace", "1.0.0"];
    installer.expect_with(
        &[OnlineInput::Offline("yes")],
        &named,
        0,
        "workspace 1.0.0 already-present\n",
    );
}

/// Offline, a rehearsal searches only its own fork's cache: the official and another fork's
/// copies of the same release cannot satisfy it, and the miss keeps its source line, home and
/// retry.
#[test]
fn an_offline_rehearsal_is_satisfied_only_by_its_own_forks_cache() {
    const VERSION: &str = "2.0.0-rc.1";
    const FIRST: &str = "example-a/winter-workspace";
    const SECOND: &str = "example-b/winter-workspace";
    let installer = Installer::new();
    for (repo, label) in [
        (WORKSPACE, "official"),
        (FIRST, "first fork"),
        (SECOND, "second fork"),
    ] {
        installer.publish_labelled(repo, VERSION, "winter-workspace", label);
    }
    let named = ["install", "workspace", VERSION];
    let fetched = format!("workspace {VERSION} fetched\n");
    installer.expect(&named, 0, &fetched);
    installer.expect_with(&[rehearse(SECOND)], &named, 0, &fetched);
    let requests = installer.source.requests().len();
    let source_line = format!(
        "winter: workspace rehearsal from {FIRST}; XDG_CACHE_HOME={}\n",
        installer.fork_home(FIRST).display()
    );

    let result = offline_call(&installer, (true, true), &named, &[rehearse(FIRST)]);
    let stderr = observed(&result, &named, 1, &format!("workspace {VERSION} failed\n"));
    assert_eq!(
        stderr,
        format!("{source_line}{}", offline_miss("workspace", VERSION))
    );
    assert_eq!(installer.source.requests().len(), requests);
    assert!(!installer.fork_home(FIRST).exists());

    // The named retry, with offline mode disabled, fills that fork's cache alone.
    let result = installer.shell(
        &format!("winter install workspace {VERSION}"),
        &[rehearse(FIRST)],
    );
    let stderr = observed(&result, &named, 0, &fetched);
    assert_eq!(stderr, source_line);
    let first = archive_path(FIRST, VERSION, "winter-workspace");
    assert_eq!(installer.source.count(&first), 1);

    for control in [(true, false), (false, true)] {
        let result = offline_call(&installer, control, &named, &[rehearse(FIRST)]);
        let present = format!("workspace {VERSION} already-present\n");
        assert_eq!(observed(&result, &named, 0, &present), source_line);
    }
    let home = installer.fork_home(FIRST);
    installer.write(
        "cwd/.winterrc",
        &format!("[versions]\nworkspace = \"{VERSION}\"\n"),
    );
    let mut call = installer.call(&["--offline", "workspace", "hi"], &[]);
    call.env.insert("XDG_CACHE_HOME".into(), home.into());
    observed(&invoke(call).unwrap(), &named, 0, "first fork hi\n");
}

/// A malformed matching override fails before the cache is read, even offline with the
/// official release cached, and never echoes its value.
#[test]
fn an_offline_malformed_override_fails_before_the_cache() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let named = ["install", "workspace", "1.0.0"];
    installer.expect(&named, 0, "workspace 1.0.0 fetched\n");
    let requests = installer.source.requests().len();
    let cache = outside_cache(&installer.cache());
    for secret in ["not-a-repository secret-7f3e", ""] {
        let result = offline_call(&installer, (true, false), &named, &[rehearse(secret)]);
        let stderr = observed(&result, &named, 1, "workspace 1.0.0 failed\n");
        assert_eq!(
            stderr,
            "winter: cannot install workspace 1.0.0: WINTER_WORKSPACE_RELEASE_REPO must be \
             owner/repo\n"
        );
    }
    assert_eq!(installer.source.requests().len(), requests);
    assert_eq!(outside_cache(&installer.cache()), cache);
}

#[test]
fn archive_attribute_records_are_not_applied() {
    for (variant, attribute) in [
        (ArchiveVariant::PaxUser, "user.fixture"),
        (ArchiveVariant::PaxQuarantine, "com.apple.quarantine"),
    ] {
        let installer = Installer::new();
        let release =
            build_fixture_archive("winter-workspace", HOST_TARGET, SCRIPT, variant).unwrap();
        assert!(
            pax_keys(&release.archive).contains(&format!("SCHILY.xattr.{attribute}")),
            "{variant:?}"
        );
        installer.publish_as(WORKSPACE, "1.0.0", "winter-workspace", SCRIPT, variant);
        installer.expect(
            &["install", "workspace", "1.0.0"],
            0,
            "workspace 1.0.0 fetched\n",
        );
        // The cache's file system keeps a `user.` attribute, so its absence below is the install's.
        let control = installer.cache().join("attribute-control");
        fs::write(&control, "").unwrap();
        set_user_attribute(&control);
        assert!(attributes(&control).contains(&"user.fixture".to_owned()));
        fs::remove_file(&control).unwrap();
        let entry =
            Installer::version_dir(&installer.cache(), "workspace", "1.0.0").join(HOST_TARGET);
        let mut paths = vec![entry.clone()];
        paths.extend(listing(&entry).iter().map(|name| entry.join(name)));
        for path in paths {
            let names = attributes(&path);
            assert!(
                !names.iter().any(|name| name == attribute),
                "{path:?}: {names:?}"
            );
            if cfg!(target_os = "macos") {
                assert!(
                    !names.iter().any(|name| name == "com.apple.quarantine"),
                    "{path:?}: {names:?}"
                );
            }
        }
    }
}

/// The PAX record keys of every entry in a `.tar.xz` archive.
fn pax_keys(archive: &[u8]) -> Vec<String> {
    use std::io::Read;
    let mut tar = Vec::new();
    lzma_rust2::XzReader::new(archive, false)
        .read_to_end(&mut tar)
        .unwrap();
    let mut keys = Vec::new();
    for entry in tar::Archive::new(tar.as_slice()).entries().unwrap() {
        let mut entry = entry.unwrap();
        if let Some(extensions) = entry.pax_extensions().unwrap() {
            for extension in extensions {
                keys.push(extension.unwrap().key().unwrap().to_owned());
            }
        }
    }
    keys
}

/// Sets `user.fixture` on `path`, failing when the file system refuses it.
fn set_user_attribute(path: &Path) {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let value = b"fixture";
    // SAFETY: `name` and the attribute name are NUL-terminated and `value` is readable.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::lsetxattr(
            name.as_ptr(),
            c"user.fixture".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
        )
    };
    // SAFETY: as above.
    #[cfg(target_os = "macos")]
    let result = unsafe {
        libc::setxattr(
            name.as_ptr(),
            c"user.fixture".as_ptr(),
            value.as_ptr().cast(),
            value.len(),
            0,
            libc::XATTR_NOFOLLOW,
        )
    };
    assert_eq!(result, 0, "{path:?}: {}", std::io::Error::last_os_error());
}

/// The extended attribute names of `path`, not following a link.
fn attributes(path: &Path) -> Vec<String> {
    use std::os::unix::ffi::OsStrExt;
    let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
    let mut names = [0u8; 4096];
    // SAFETY: `name` is NUL-terminated and `names` is writable for its length.
    #[cfg(target_os = "linux")]
    let size = unsafe { libc::llistxattr(name.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
    // SAFETY: as above.
    #[cfg(target_os = "macos")]
    let size = unsafe {
        libc::listxattr(
            name.as_ptr(),
            names.as_mut_ptr().cast(),
            names.len(),
            libc::XATTR_NOFOLLOW,
        )
    };
    assert!(size >= 0, "{path:?}: {}", std::io::Error::last_os_error());
    names[..size as usize]
        .split(|byte| *byte == 0)
        .filter(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect()
}

/// A release of `repo` listing the files of every role it serves, flagged as its version reads.
fn release_row(repo: &str, version: &str) -> ReleaseRow {
    let executables: &[&str] = match repo {
        FLEET => &["winter-hub", "winter-runner"],
        _ => &["winter-workspace"],
    };
    let mut row = ReleaseRow::new(&format!("v{version}"));
    for executable in executables {
        row = row.uploaded(executable, HOST_TARGET);
    }
    row.prerelease = version.contains('-');
    row
}

fn collection_requests(source: &FixtureReleaseSource) -> usize {
    source
        .requests()
        .iter()
        .filter(|request| request.kind == RequestKind::Collection)
        .count()
}

#[test]
fn only_a_literal_exact_install_uses_its_fork_even_at_the_identical_version() {
    const FORK: &str = "example/workspace-fork";
    const FLEET_FORK: &str = "example/fleet-fork";
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    installer.publish(FORK, "1.0.0", "winter-workspace");
    installer.list(WORKSPACE, &["1.0.0"]);
    let forks = [
        rehearse(FORK),
        OnlineInput::ReleaseRepo(Role::Hub, FLEET_FORK),
        OnlineInput::ReleaseRepo(Role::Runner, FLEET_FORK),
    ];
    installer.write("cwd/.winterrc", "[versions]\nworkspace = \"1.0.0\"\n");
    let official = Installer::version_dir(&installer.cache(), "workspace", "1.0.0");
    let forked = Installer::version_dir(&installer.fork_home(FORK), "workspace", "1.0.0");

    for (arguments, stdout) in [
        (&["install"][..], "workspace 1.0.0 fetched\n"),
        (
            &["install", "workspace"],
            "workspace 1.0.0 already-present\n",
        ),
        (
            &["install", "workspace", "latest"],
            "workspace 1.0.0 already-present\n",
        ),
    ] {
        let stderr = installer.expect_with(&forks, arguments, 0, stdout);
        assert!(stderr.is_empty(), "{arguments:?}: {stderr}");
    }
    assert_eq!(listing(&official), one_entry());
    assert!(!installer.cache().join("winter/rehearsals").exists());

    let named = ["install", "workspace", "1.0.0"];
    let stderr = installer.expect_with(&forks, &named, 0, "workspace 1.0.0 fetched\n");
    assert_eq!(
        stderr,
        format!(
            "winter: workspace rehearsal from {FORK}; XDG_CACHE_HOME={}\n",
            installer.fork_home(FORK).display()
        )
    );
    assert_eq!(listing(&forked), one_entry());
    for repo in [WORKSPACE, FORK] {
        let archive = archive_path(repo, "1.0.0", "winter-workspace");
        assert_eq!(installer.source.count(&archive), 1, "{repo}");
    }

    // A malformed value fails only the explicit install of its role.
    let malformed = [rehearse("not a repository")];
    for arguments in [
        &["install"][..],
        &["install", "workspace"],
        &["install", "workspace", "latest"],
    ] {
        let stdout = "workspace 1.0.0 already-present\n";
        installer.expect_with(&malformed, arguments, 0, stdout);
    }
    let requests = installer.source.requests().len();
    installer.expect_with(&malformed, &named, 1, "workspace 1.0.0 failed\n");
    assert_eq!(installer.source.requests().len(), requests);
}

#[test]
fn latest_installs_the_highest_stable_release_and_names_the_surviving_selection() {
    let installer = Installer::new();
    for version in ["1.0.0", "2.0.0", "3.0.0-rc.1"] {
        installer.publish(FLEET, version, "winter-hub");
    }
    installer.list(FLEET, &["1.0.0", "3.0.0-rc.1", "2.0.0"]);
    let notice = |word: &str, file: &Path| {
        format!(
            "winter: installed hub 2.0.0; 1.0.0 still selected by {word} {}\n",
            file.display()
        )
    };

    // An unselected role resolves to latest, with nothing to note.
    let stderr = installer.expect(&["install", "hub"], 0, "hub 2.0.0 fetched\n");
    assert!(stderr.is_empty(), "{stderr}");

    let latest = ["install", "hub", "latest"];
    let present = "hub 2.0.0 already-present\n";
    let select = "[versions]\nhub = \"1.0.0\"\n";
    let user = installer.write("config/winter/config.toml", select);
    let stderr = installer.expect(&latest, 0, present);
    assert_eq!(stderr, notice("default", &user));
    let rc = installer.write("cwd/.winterrc", select);
    let stderr = installer.expect(&latest, 0, present);
    assert_eq!(stderr, notice("directory", &rc));

    // Role-only follows the selection without discovery.
    let discovered = collection_requests(&installer.source);
    installer.expect(&["install", "hub"], 0, "hub 1.0.0 fetched\n");
    assert_eq!(collection_requests(&installer.source), discovered);

    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    installer.list(WORKSPACE, &["1.0.0"]);
    let pin = installer.write(
        "cwd/.winter/config.toml",
        "[versions]\nworkspace = \"0.9.0\"\n",
    );
    let stderr = installer.expect(
        &["install", "workspace", "latest"],
        0,
        "workspace 1.0.0 fetched\n",
    );
    assert_eq!(
        stderr,
        format!(
            "winter: installed workspace 1.0.0; 0.9.0 still selected by pin {}\n",
            pin.display()
        )
    );
    let prerelease = Installer::version_dir(&installer.cache(), "hub", "3.0.0-rc.1");
    assert!(!prerelease.exists());
}

#[test]
fn no_lower_release_is_installed_in_place_of_an_undiscovered_or_unfetchable_latest() {
    let installer = Installer::new();
    installer.publish(FLEET, "1.0.0", "winter-hub");
    let latest = ["install", "hub", "latest"];
    let failed = "hub - failed\n";

    installer.list(FLEET, &["2.0.0-rc.1"]);
    let stderr = installer.expect(&latest, 1, failed);
    assert_eq!(
        stderr,
        format!(
            "winter: cannot install hub: no stable hub release for {HOST_TARGET}; inspect \
             `winter list hub --available`\n"
        )
    );

    installer.source.set_collection(
        FLEET,
        vec![
            CollectionPage::rows(&[release_row(FLEET, "1.0.0")]),
            CollectionPage::raw("not json"),
        ],
    );
    let stderr = installer.expect(&["install", "hub"], 1, failed);
    assert_eq!(
        stderr,
        format!("winter: cannot install hub: catalog {FLEET}, page 2: invalid catalog page\n")
    );

    // The winning release lists a checksum that cannot be fetched.
    installer.list(FLEET, &["1.0.0", "2.0.0"]);
    let stderr = installer.expect(&latest, 1, "hub 2.0.0 failed\n");
    assert!(
        stderr.starts_with("winter: cannot install hub 2.0.0: "),
        "{stderr}"
    );
    let lower = archive_path(FLEET, "1.0.0", "winter-hub");
    assert_eq!(installer.source.count(&lower), 0);
    let entry = Installer::version_dir(&installer.cache(), "hub", "1.0.0");
    assert!(!entry.exists());
}

#[test]
fn offline_installs_a_cached_selection_and_discovers_nothing() {
    let installer = Installer::new();
    installer.publish(FLEET, "1.0.0", "winter-hub");
    installer.list(FLEET, &["1.0.0"]);
    installer.expect(&["install", "hub", "1.0.0"], 0, "hub 1.0.0 fetched\n");
    installer.write("cwd/.winterrc", "[versions]\nhub = \"1.0.0\"\n");
    let requests = installer.source.requests().len();

    let cached = ["--offline", "install", "hub"];
    installer.expect(&cached, 0, "hub 1.0.0 already-present\n");
    for (arguments, role) in [
        (&["--offline", "install", "hub", "latest"][..], "hub"),
        (&["--offline", "install", "runner"], "runner"),
    ] {
        let stderr = installer.expect(arguments, 1, &format!("{role} - failed\n"));
        assert_eq!(
            stderr,
            format!(
                "winter: cannot install {role}: release information requires online access; \
                 omit --offline and unset WINTER_OFFLINE\n"
            )
        );
    }
    assert_eq!(installer.source.requests().len(), requests);
}
