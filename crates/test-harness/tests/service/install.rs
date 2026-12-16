//! The built launcher installing from loopback fixture release sources into an isolated cache,
//! including what only separate `winter` processes show: concurrent and interrupted installs,
//! the TLS trust and proxy of the transport, offline dispatch, and rehearsal from forks.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::net::TcpListener;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

use winter_test_harness::{
    ArchiveVariant, FIXTURE_CA, FixtureConnectProxy, FixtureReleaseSource, HOST_TARGET, Hold,
    Invocation, Observation, RuntimeFixture, SourceResponse, Termination, TestSignal,
    build_fixture_archive, invoke, start,
};

use winter_platform::Limits;

use super::{Inputs, args, inputs, isolated};

const WORKSPACE: &str = "c5xlabs/winter-workspace";
const FLEET: &str = "c5xlabs/winter-fleet";
const SCRIPT: &[u8] = b"#!/bin/sh\necho \"stand-in workspace $*\"\n";
const BASES: [&str; 2] = ["WINTER_RELEASE_DOWNLOAD_URL", "WINTER_RELEASE_API_URL"];
/// The release bases and every proxy variable, in either case. Each one a launch sets must name a
/// loopback fixture; the bases are always set, so no request can reach a default host.
const ENDPOINTS: [&str; 8] = [
    "WINTER_RELEASE_DOWNLOAD_URL",
    "WINTER_RELEASE_API_URL",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
];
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
struct Installer {
    input: Inputs,
    fixture: RuntimeFixture,
    source: FixtureReleaseSource,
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
    fn new() -> Self {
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
    fn publish(&self, repo: &str, version: &str, executable: &str) {
        self.publish_as(repo, version, executable, SCRIPT, ArchiveVariant::Valid);
    }

    /// Publishes a stand-in that answers with `label` and its arguments.
    fn publish_labelled(&self, repo: &str, version: &str, executable: &str, label: &str) {
        let script = format!("#!/bin/sh\necho \"{label} $*\"\n");
        let bytes = script.as_bytes();
        self.publish_as(repo, version, executable, bytes, ArchiveVariant::Valid);
    }

    fn publish_as(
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

    /// A launch with both bases at the fixture source's loopback HTTP endpoint, then `overrides`.
    fn call(&self, arguments: &[&str], overrides: &[(&str, &str)]) -> Invocation {
        let mut call = self.fixture.invocation(&self.input.cli);
        call.args = args(arguments);
        self.configure(call, overrides)
    }

    /// Runs `command` as a shell would, with the built launcher first on `PATH` as `winter`.
    fn shell(&self, command: &str, overrides: &[(&str, &str)]) -> Observation {
        let bin = self.fixture.path().join("bin");
        let launcher = bin.join("winter");
        if !launcher.exists() {
            symlink(&self.input.cli, launcher).unwrap();
            *self.written.borrow_mut() = outside_cache(self.fixture.path());
        }
        let mut call = self.fixture.invocation("/bin/sh");
        call.args = args(&["-c", command]);
        let path = format!("{}:/usr/bin:/bin", bin.display());
        call.env.insert("PATH".into(), path.into());
        invoke(self.configure(call, overrides)).unwrap()
    }

    /// `call` with both release bases at the fixture source and `overrides` added.
    fn configure(&self, mut call: Invocation, overrides: &[(&str, &str)]) -> Invocation {
        call.timeout = PATIENCE + Duration::from_secs(10);
        for base in BASES {
            call.env
                .insert(base.into(), self.source.http_base.clone().into());
        }
        for (name, value) in overrides {
            call.env.insert((*name).into(), (*value).into());
        }
        for name in ENDPOINTS {
            if let Some(value) = call.env.get(std::ffi::OsStr::new(name)) {
                let value = value.to_str().unwrap();
                assert!(
                    ["http://127.0.0.1:", "https://127.0.0.1:"]
                        .iter()
                        .any(|loopback| value.starts_with(loopback)),
                    "{name}={value} is not a loopback fixture"
                );
            }
        }
        call
    }

    fn run(&self, arguments: &[&str], overrides: &[(&str, &str)]) -> Observation {
        invoke(self.call(arguments, overrides)).unwrap()
    }

    /// Runs the launcher and checks its whole stdout and exit code; returns its stderr.
    fn expect(&self, arguments: &[&str], code: i32, stdout: &str) -> String {
        self.expect_with(&[], arguments, code, stdout)
    }

    /// [`expect`](Self::expect) with `overrides` added to the launcher's environment.
    fn expect_with(
        &self,
        overrides: &[(&str, &str)],
        arguments: &[&str],
        code: i32,
        stdout: &str,
    ) -> String {
        observed(&self.run(arguments, overrides), arguments, code, stdout)
    }

    /// Writes a file of the tree outside the cache, which the drop check then expects.
    fn write(&self, name: &str, content: &str) -> PathBuf {
        let file = self.fixture.path().join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, content).unwrap();
        *self.written.borrow_mut() = outside_cache(self.fixture.path());
        file
    }

    fn cache(&self) -> PathBuf {
        self.fixture.path().join("cache")
    }

    /// The cache home a rehearsal from `repo` installs into and reports.
    fn fork_home(&self, repo: &str) -> PathBuf {
        self.cache().join("winter/rehearsals").join(repo)
    }

    /// The directory of a role's version in the cache at `home`.
    fn version_dir(home: &Path, role: &str, version: &str) -> PathBuf {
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

#[test]
fn the_command_an_uncached_dispatch_names_makes_it_run() {
    const VARIABLE: &str = "WINTER_WORKSPACE_RELEASE_REPO";
    for value in [
        None,
        Some("example/workspace-fork"),
        Some("not a repository"),
    ] {
        let installer = Installer::new();
        installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
        installer.write("cwd/.winterrc", "[versions]\nworkspace = \"1.0.0\"\n");
        let overrides: Vec<(&str, &str)> = value.map(|v| (VARIABLE, v)).into_iter().collect();
        let dispatch = ["workspace", "hello"];

        let stderr = installer.expect_with(&overrides, &dispatch, 127, "");
        let lines: Vec<&str> = stderr.lines().collect();
        assert_eq!(lines.len(), 2, "{stderr}");
        let command = lines[1]
            .strip_prefix("winter: run `")
            .and_then(|line| line.strip_suffix("` to fetch it"))
            .unwrap_or_else(|| panic!("{stderr}"));
        let unset = value.map_or_else(String::new, |_| format!("env -u {VARIABLE} "));
        assert_eq!(command, format!("{unset}winter install workspace 1.0.0"));
        assert!(installer.source.requests().is_empty());

        let result = installer.shell(command, &overrides);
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

        installer.expect_with(&overrides, &dispatch, 0, "stand-in workspace hello\n");
    }
}

#[test]
fn a_rehearsed_release_is_fetched_from_the_fork() {
    let installer = Installer::new();
    installer.publish("example/workspace-fork", "1.0.0", "winter-workspace");

    let stderr = installer.expect_with(
        &[("WINTER_WORKSPACE_RELEASE_REPO", "example/workspace-fork")],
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
    for process in &running {
        assert!(!process.has_exited().unwrap(), "an install finished early");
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
    let trusted = [
        (BASES[0], https.as_str()),
        (BASES[1], https.as_str()),
        ("SSL_CERT_FILE", ca.to_str().unwrap()),
    ];
    let stderr = installer.expect_with(&trusted, &named, 0, "workspace 1.0.0 fetched\n");
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(installer.source.count(&archive), 2);

    // Without the authority, the host store does not trust the fixture.
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    let https = installer.source.https_base.clone();
    let untrusted = [(BASES[0], https.as_str()), (BASES[1], https.as_str())];
    let stderr = installer.expect_with(&untrusted, &named, 1, failed);
    assert!(stderr.starts_with(network), "{stderr}");
    assert!(listing(&installer.cache()).is_empty());

    // An empty store leaves plain loopback HTTP working and fails HTTPS.
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    installer.publish(WORKSPACE, "2.0.0", "winter-workspace");
    let empty = installer.write("trust/empty.pem", "");
    let empty = ("SSL_CERT_FILE", empty.to_str().unwrap());
    installer.expect_with(&[empty], &named, 0, "workspace 1.0.0 fetched\n");
    let https = installer.source.https_base.clone();
    let stderr = installer.expect_with(
        &[
            empty,
            (BASES[0], https.as_str()),
            (BASES[1], https.as_str()),
        ],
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
        &[
            (BASES[0], https.as_str()),
            (BASES[1], https.as_str()),
            ("SSL_CERT_FILE", ca.to_str().unwrap()),
        ],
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
    for (case, tunnelled) in [
        (&[("HTTPS_PROXY", "")][..], true),
        (&[("HTTPS_PROXY", ""), ("NO_PROXY", "127.0.0.1")][..], false),
        (&[("ALL_PROXY", "")][..], false),
        (&[("HTTP_PROXY", "")][..], false),
    ] {
        let installer = Installer::new();
        installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
        let address = installer.source.http_base["http://".len()..]
            .parse()
            .unwrap();
        let proxy = FixtureConnectProxy::new(vec![address]).unwrap();
        let url = format!("http://{}", proxy.address);
        let overrides: Vec<(&str, &str)> = case
            .iter()
            .map(|&(name, value)| {
                (
                    name,
                    if value.is_empty() {
                        url.as_str()
                    } else {
                        value
                    },
                )
            })
            .collect();

        installer.expect_with(
            &overrides,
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
    let offline = [(BASES[0], closed.as_str()), (BASES[1], closed.as_str())];

    let stderr = installer.expect_with(&offline, &named, 0, "workspace 1.0.0 already-present\n");
    assert!(stderr.is_empty(), "{stderr}");
    installer.write("cwd/.winterrc", "[versions]\nworkspace = \"1.0.0\"\n");
    installer.expect_with(&offline, &["workspace", "hi"], 0, "stand-in workspace hi\n");
    assert_eq!(installer.source.requests().len(), requests);
}

#[test]
fn forks_at_the_official_version_keep_their_own_entries() {
    const VERSION: &str = "2.0.0-rc.1";
    const FIRST: &str = "example-a/winter-workspace";
    const SECOND: &str = "example-b/winter-workspace";
    const REPO: &str = "WINTER_WORKSPACE_RELEASE_REPO";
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

    let stderr = installer.expect_with(&[(REPO, FIRST)], &named, 0, &fetched);
    assert_eq!(stderr, rehearsal(FIRST));
    let stderr = installer.expect(&named, 0, &fetched);
    assert!(stderr.is_empty(), "{stderr}");
    let stderr = installer.expect_with(&[(REPO, SECOND)], &named, 0, &fetched);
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
        let home = ("XDG_CACHE_HOME", home.to_str().unwrap());
        installer.expect_with(&[home], &dispatch, 0, &format!("{label} hi\n"));
    }
    installer.expect_with(&[(REPO, FIRST)], &dispatch, 0, "official hi\n");

    let closed = closed_base();
    let offline = [
        (BASES[0], closed.as_str()),
        (BASES[1], closed.as_str()),
        (REPO, FIRST),
    ];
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
        ("WINTER_WORKSPACE_RELEASE_REPO", WORKSPACE_FORK),
        ("WINTER_HUB_RELEASE_REPO", FLEET_FORK),
        ("WINTER_RUNNER_RELEASE_REPO", FLEET_FORK),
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
        let home = ("XDG_CACHE_HOME", home.to_str().unwrap());
        installer.expect_with(&[home], &[role, "hi"], 0, &format!("fork {role} hi\n"));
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
    const REPO: &str = "WINTER_WORKSPACE_RELEASE_REPO";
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
        let stderr = installer.expect_with(&[(REPO, fork)], &named, 1, "workspace 1.0.0 failed\n");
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
    let stderr = installer.expect_with(&[(REPO, secret)], &named, 1, "workspace 1.0.0 failed\n");
    assert_eq!(
        stderr,
        "winter: cannot install workspace 1.0.0: WINTER_WORKSPACE_RELEASE_REPO must be owner/repo\n"
    );
    assert_eq!(installer.source.requests().len(), seen);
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
