//! Competing built launchers sharing the same defaults and version cache.

use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::time::{Duration, Instant};

use winter_test_harness::{
    Hold, Observation, SourceResponse, StandIn, Termination, invoke, start, start_stderr_gated,
    write_cached_component,
};

use super::{first_launch::Launcher, lock_holder};

const FLEET: &str = "c5xlabs/winter-fleet";
const WORKSPACE: &str = "c5xlabs/winter-workspace";
const WAIT: Duration = Duration::from_secs(20);

fn defaults_lock(launcher: &Launcher) -> std::path::PathBuf {
    let dir = launcher.path("config/winter");
    fs::create_dir_all(&dir).unwrap();
    winter_test_harness::lock_holder::defaults_lock(&dir, &launcher.path("cache"))
}

fn archive(version: &str) -> String {
    asset(FLEET, "hub", version)
}

fn assert_entry(launcher: &Launcher, role: &str, version: &str) {
    let entry = launcher.path(&format!(
        "cache/winter/versions/{role}/{version}/{}",
        winter_test_harness::HOST_TARGET
    ));
    let manifest = fs::read_to_string(entry.join("component.toml")).unwrap();
    assert!(
        manifest.contains(&format!("role = \"{role}\"")),
        "{manifest}"
    );
    assert!(
        manifest.contains(&format!("version = \"{version}\"")),
        "{manifest}"
    );
    assert!(
        manifest.contains(&format!(
            "target = \"{}\"",
            winter_test_harness::HOST_TARGET
        )),
        "{manifest}"
    );
    assert!(manifest.contains("handoff = 1"), "{manifest}");
    let executable = manifest
        .lines()
        .find_map(|line| line.strip_prefix("executable = \"")?.strip_suffix('"'))
        .unwrap();
    assert_eq!(
        std::path::Path::new(executable).file_name().unwrap(),
        format!("winter-{role}").as_str()
    );
    let executable = entry.join(executable);
    assert!(executable.is_file());
    assert_ne!(
        fs::metadata(executable).unwrap().permissions().mode() & 0o111,
        0
    );
}

fn asset(repo: &str, role: &str, version: &str) -> String {
    format!(
        "/{repo}/releases/download/v{version}/winter-{role}-{}.tar.xz",
        winter_test_harness::HOST_TARGET
    )
}

fn assert_requests(launcher: &Launcher, collections: &[&str], assets: &[String]) {
    let mut expected: Vec<String> = collections
        .iter()
        .map(|repo| format!("/repos/{repo}/releases?per_page=100&page=1"))
        .collect();
    for path in assets {
        expected.push(path.clone());
        expected.push(format!("{path}.sha256"));
    }
    let mut actual: Vec<_> = launcher
        .source
        .requests()
        .into_iter()
        .map(|request| request.path)
        .collect();
    expected.sort();
    actual.sort();
    assert_eq!(actual, expected);
}

fn check(result: &Observation, code: i32, stdout: &str, stderr: &str) {
    assert_eq!(
        result.termination,
        Termination::Code(code),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, stdout.as_bytes());
    assert_eq!(result.stderr, stderr.as_bytes());
}

fn hold_archive(launcher: &Launcher, version: &str) -> Hold {
    let hold = Hold::new(WAIT);
    launcher.source.set_responses(
        &archive(version),
        vec![SourceResponse::Hold(
            hold.clone(),
            Box::new(SourceResponse::Normal),
        )],
    );
    hold
}

#[test]
fn first_launches_with_different_discoveries_run_the_first_saved_default() {
    for first_wins in [true, false] {
        let launcher = Launcher::new();
        let (held, later) = ("1.0.0", "2.0.0");
        let winner = if first_wins { held } else { later };
        launcher.publish(FLEET, "hub", &[held], "official");
        let hold = hold_archive(&launcher, held);
        let first = start(launcher.call(Some(&[]), &["hub", "first"])).unwrap();
        assert!(hold.wait_for_arrival(WAIT));
        assert!(!launcher.user().exists());

        launcher.publish(FLEET, "hub", &[later], "official");
        let second_hold = hold_archive(&launcher, later);
        let second = start(launcher.call(Some(&[]), &["hub", "second"])).unwrap();
        assert!(second_hold.wait_for_arrival(WAIT));
        if first_wins {
            hold.release();
            check(
                &first.finish().unwrap(),
                0,
                &format!("official {winner} first\n"),
                &format!("winter: saved hub {winner} as your default\n"),
            );
            second_hold.release();
            check(
                &second.finish().unwrap(),
                0,
                &format!("official {winner} second\n"),
                "",
            );
        } else {
            second_hold.release();
            check(
                &second.finish().unwrap(),
                0,
                &format!("official {winner} second\n"),
                &format!("winter: saved hub {winner} as your default\n"),
            );
            hold.release();
            check(
                &first.finish().unwrap(),
                0,
                &format!("official {winner} first\n"),
                "",
            );
        }
        assert_eq!(
            fs::read_to_string(launcher.user()).unwrap(),
            format!("[versions]\nhub = \"{winner}\"\n")
        );
        for version in [held, later] {
            assert_eq!(launcher.source.count(&archive(version)), 1);
            assert_eq!(
                launcher
                    .source
                    .count(&format!("{}.sha256", archive(version))),
                1
            );
            assert_entry(&launcher, "hub", version);
        }
        assert_eq!(launcher.source.requests().len(), 6);
        assert_requests(&launcher, &[FLEET, FLEET], &[archive(held), archive(later)]);
    }
}

#[test]
fn stale_use_does_not_overwrite_a_later_use() {
    let launcher = Launcher::new();
    launcher.publish(FLEET, "hub", &["2.0.0", "3.0.0"], "official");
    write_cached_component(
        &launcher.path("cache"),
        "hub",
        "3.0.0",
        StandIn::Script("echo cached-hub"),
    )
    .unwrap();
    launcher.write("config/winter/config.toml", "[versions]\nhub = \"1.0.0\"\n");
    let hold = hold_archive(&launcher, "2.0.0");
    let first = start(launcher.call(Some(&[]), &["use", "hub", "2.0.0"])).unwrap();
    assert!(hold.wait_for_arrival(WAIT));
    let second = invoke(launcher.call(Some(&[]), &["use", "hub", "3.0.0"])).unwrap();
    check(&second, 0, "hub default 3.0.0\n", "");
    hold.release();
    let first = first.finish().unwrap();
    check(
        &first,
        1,
        "",
        "winter: cannot use hub 2.0.0: hub default changed; inspect `winter list hub` and retry\n",
    );
    assert_eq!(
        fs::read_to_string(launcher.user()).unwrap(),
        "[versions]\nhub = \"3.0.0\"\n"
    );
    assert_eq!(launcher.source.count(&archive("2.0.0")), 1);
    assert_eq!(
        launcher
            .source
            .count(&format!("{}.sha256", archive("2.0.0"))),
        1
    );
    assert_eq!(launcher.source.count(&archive("3.0.0")), 0);
    for version in ["2.0.0", "3.0.0"] {
        assert_entry(&launcher, "hub", version);
    }
    assert_eq!(launcher.source.requests().len(), 2);
    assert_requests(&launcher, &[], &[archive("2.0.0")]);
}

#[test]
fn first_launch_preserves_an_independent_default_saved_during_download() {
    let launcher = Launcher::new();
    launcher.publish(FLEET, "hub", &["2.0.0"], "official");
    write_cached_component(
        &launcher.path("cache"),
        "runner",
        "1.0.0",
        StandIn::Copy(&launcher.input.process_fixture),
    )
    .unwrap();
    let hold = hold_archive(&launcher, "2.0.0");
    let first = start(launcher.call(Some(&[]), &["hub", "first"])).unwrap();
    assert!(hold.wait_for_arrival(WAIT));
    let edit = invoke(launcher.call(None, &["use", "runner", "1.0.0"])).unwrap();
    check(&edit, 0, "runner default 1.0.0\n", "");
    hold.release();
    check(
        &first.finish().unwrap(),
        0,
        "official 2.0.0 first\n",
        "winter: saved hub 2.0.0 as your default\n",
    );
    assert_eq!(
        fs::read_to_string(launcher.user()).unwrap(),
        "[versions]\nrunner = \"1.0.0\"\nhub = \"2.0.0\"\n"
    );
    assert_eq!(launcher.source.count(&archive("2.0.0")), 1);
    assert_eq!(launcher.source.requests().len(), 3);
    assert_requests(&launcher, &[FLEET], &[archive("2.0.0")]);
    assert_entry(&launcher, "hub", "2.0.0");
}

#[test]
fn another_workspaces_pin_recovers_after_retirement() {
    let launcher = Launcher::new();
    launcher.publish(WORKSPACE, "workspace", &["1.0.0", "2.0.0"], "official");
    let pin = launcher.write(
        "other/.winter/config.toml",
        "[versions]\nworkspace = \"1.0.0\"\n",
    );
    let defaults = "[versions]\nhub = \"3.0.0\"\n";
    launcher.write("config/winter/config.toml", defaults);
    let install = invoke(launcher.call(Some(&[]), &["install", "workspace", "1.0.0"])).unwrap();
    check(&install, 0, "workspace 1.0.0 fetched\n", "");
    let removed = invoke(launcher.call(Some(&[]), &["uninstall", "workspace", "1.0.0"])).unwrap();
    check(&removed, 0, "workspace 1.0.0 removed\n", "");
    let requests = launcher.source.requests().len();
    let mut offline = launcher.call(None, &["workspace", "offline"]);
    offline.cwd = launcher.path("other");
    let missed = invoke(offline).unwrap();
    assert_eq!(missed.termination, Termination::Code(127));
    assert!(missed.stdout.is_empty());
    let stderr = String::from_utf8(missed.stderr).unwrap();
    let entry = launcher.path(&format!(
        "cache/winter/versions/workspace/1.0.0/{}",
        winter_test_harness::HOST_TARGET
    ));
    assert_eq!(
        stderr,
        format!(
            "winter: cannot run workspace: version 1.0.0 (from {}) is not cached; expected {}\nwinter: run `winter install workspace 1.0.0` without --offline or WINTER_OFFLINE to fetch it\n",
            pin.display(),
            entry.display()
        )
    );
    assert_eq!(launcher.source.requests().len(), requests);
    let mut online = launcher.call(Some(&[]), &["workspace", "online"]);
    online.cwd = launcher.path("other");
    check(&invoke(online).unwrap(), 0, "official 1.0.0 online\n", "");
    let asset = format!(
        "/{WORKSPACE}/releases/download/v1.0.0/winter-workspace-{}.tar.xz",
        winter_test_harness::HOST_TARGET
    );
    assert_eq!(launcher.source.count(&asset), 2);
    assert_eq!(launcher.source.count(&format!("{asset}.sha256")), 2);
    assert_eq!(launcher.source.requests().len(), requests + 2);
    assert_requests(&launcher, &[], &[asset.clone(), asset]);
    assert_eq!(
        fs::read_to_string(pin).unwrap(),
        "[versions]\nworkspace = \"1.0.0\"\n"
    );
    assert_eq!(fs::read_to_string(launcher.user()).unwrap(), defaults);
    assert_entry(&launcher, "workspace", "1.0.0");
}

// Lock probes run in a child: a descriptor locked in this test process could leak into
// unrelated tests' forks. The child never waits for the lock.
#[test]
fn lock_probe_child() {
    let Some(path) = std::env::var_os("WINTER_CONTENTION_PROBE") else {
        return;
    };
    let file = fs::OpenOptions::new().read(true).open(path).unwrap();
    let mode = if std::env::var_os("WINTER_CONTENTION_EXCLUSIVE").is_some() {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };
    // SAFETY: the descriptor belongs to the open file and flock takes no pointers.
    let result = unsafe { libc::flock(file.as_raw_fd(), mode | libc::LOCK_NB) };
    if result == 0 {
        println!("probe-free");
    } else {
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::WouldBlock
        );
        println!("probe-busy");
    }
}

fn wait_locked(launcher: &Launcher, lock: &Path) {
    wait_locked_mode(launcher, lock, false);
}

fn wait_locked_mode(launcher: &Launcher, lock: &Path, exclusive: bool) {
    wait_probe(launcher, lock, exclusive, true);
}

fn wait_probe(launcher: &Launcher, lock: &Path, exclusive: bool, busy: bool) {
    let deadline = Instant::now() + WAIT;
    loop {
        if lock.exists() {
            let mut call = launcher
                .fixture
                .invocation(std::env::current_exe().unwrap());
            call.args = [
                "--exact",
                "version_contention::lock_probe_child",
                "--nocapture",
            ]
            .map(Into::into)
            .to_vec();
            call.env
                .insert("WINTER_CONTENTION_PROBE".into(), lock.into());
            if exclusive {
                call.env
                    .insert("WINTER_CONTENTION_EXCLUSIVE".into(), "1".into());
            }
            call.timeout = Duration::from_secs(3);
            let result = invoke(call).unwrap();
            assert_eq!(result.termination, Termination::Code(0));
            let observed = result
                .stdout
                .windows(b"probe-busy".len())
                .any(|w| w == b"probe-busy");
            if observed == busy {
                return;
            }
        }
        assert!(
            Instant::now() < deadline,
            "timed out observing {}",
            lock.display()
        );
        std::thread::yield_now();
    }
}

fn target_lock(launcher: &Launcher) -> std::path::PathBuf {
    launcher.path(&format!(
        "cache/winter/versions/hub/2.0.0/{}.lock",
        winter_test_harness::HOST_TARGET
    ))
}

#[test]
fn default_commit_protects_an_entry_from_competing_retirement() {
    let launcher = Launcher::new();
    launcher.publish(FLEET, "hub", &["2.0.0"], "hub");
    check(
        &invoke(launcher.call(Some(&[]), &["install", "hub", "2.0.0"])).unwrap(),
        0,
        "hub 2.0.0 fetched\n",
        "",
    );
    let config_lock = defaults_lock(&launcher);
    fs::create_dir_all(config_lock.parent().unwrap()).unwrap();
    let gate = launcher.path("tmp/default-release");
    let holder = lock_holder::hold_lock(&launcher.fixture, &config_lock, &gate);
    let set = start(launcher.call(None, &["use", "hub", "2.0.0"])).unwrap();
    let entry = launcher.path(&format!(
        "cache/winter/versions/hub/2.0.0/{}",
        winter_test_harness::HOST_TARGET
    ));
    wait_locked_mode(&launcher, &entry, true);
    wait_probe(&launcher, &entry, false, false);
    let retire = start(launcher.call(None, &["uninstall", "hub", "2.0.0"])).unwrap();
    wait_locked(&launcher, &target_lock(&launcher));
    fs::write(gate, "").unwrap();
    assert_eq!(holder.finish().unwrap().termination, Termination::Code(0));
    check(&set.finish().unwrap(), 0, "hub default 2.0.0\n", "");
    check(
        &retire.finish().unwrap(),
        1,
        "",
        &format!(
            "winter: cannot uninstall hub 2.0.0: protected by default {}; winter use hub --clear\n",
            launcher.user().display()
        ),
    );
    assert_eq!(
        fs::read_to_string(launcher.user()).unwrap(),
        "[versions]\nhub = \"2.0.0\"\n"
    );
    assert_eq!(launcher.source.requests().len(), 2);
    assert_requests(&launcher, &[], &[archive("2.0.0")]);
    check(
        &invoke(launcher.call(None, &["hub", "after"])).unwrap(),
        0,
        "hub 2.0.0 after\n",
        "",
    );
    assert_entry(&launcher, "hub", "2.0.0");
}

#[test]
fn one_off_pre_exec_guard_precedes_competing_retirement() {
    let launcher = Launcher::new();
    let executable = write_cached_component(
        &launcher.path("cache"),
        "hub",
        "2.0.0",
        StandIn::Copy(&launcher.input.process_fixture),
    )
    .unwrap();
    let entry = executable.parent().unwrap().parent().unwrap();
    let mut run =
        start_stderr_gated(launcher.call(None, &["-v", "run", "hub", "2.0.0", "--", "once"]))
            .unwrap();
    // The shared guard and full stderr pipe constrain the handoff, but do not witness
    // the launcher entering its diagnostic write.
    wait_locked_mode(&launcher, entry, true);
    wait_probe(&launcher, entry, false, false);
    let retire = start(launcher.call(None, &["uninstall", "hub", "2.0.0"])).unwrap();
    wait_locked(&launcher, &target_lock(&launcher));
    run.release_stderr().unwrap();
    let result = run.finish().unwrap();
    assert_eq!(result.termination, Termination::Code(0));
    assert_eq!(
        result.stderr,
        format!("winter: executing {}\n", executable.display()).as_bytes()
    );
    let record = winter_test_harness::Record::decode(&result.stdout).expect("the stand-in ran");
    assert_eq!(record.argv, [executable.as_os_str(), "once".as_ref()]);
    check(&retire.finish().unwrap(), 0, "hub 2.0.0 removed\n", "");
    assert!(!executable.exists());
    assert!(!launcher.user().exists());
    assert!(launcher.source.requests().is_empty());
}

#[test]
fn all_role_update_keeps_its_initial_view_when_later_roles_change() {
    let launcher = Launcher::new();
    launcher.publish(WORKSPACE, "workspace", &["2.0.0"], "workspace");
    launcher.publish(FLEET, "runner", &["1.0.0"], "runner");
    write_cached_component(
        &launcher.path("cache"),
        "hub",
        "3.0.0",
        StandIn::Script("echo cached-hub"),
    )
    .unwrap();
    launcher.write(
        "config/winter/config.toml",
        "[versions]\nworkspace = \"1.0.0\"\nhub = \"1.0.0\"\n",
    );
    check(
        &invoke(launcher.call(Some(&[]), &["runner", "first"])).unwrap(),
        0,
        "runner 1.0.0 first\n",
        "winter: saved runner 1.0.0 as your default\n",
    );
    launcher.publish(FLEET, "hub", &["2.0.0"], "hub");
    launcher.publish(FLEET, "runner", &["2.0.0"], "runner");
    let path = format!(
        "/{WORKSPACE}/releases/download/v2.0.0/winter-workspace-{}.tar.xz",
        winter_test_harness::HOST_TARGET
    );
    let hold = Hold::new(WAIT);
    launcher.source.set_responses(
        &path,
        vec![SourceResponse::Hold(
            hold.clone(),
            Box::new(SourceResponse::Normal),
        )],
    );
    let update = start(launcher.call(Some(&[]), &["update"])).unwrap();
    assert!(hold.wait_for_arrival(WAIT));
    check(
        &invoke(launcher.call(None, &["use", "hub", "3.0.0"])).unwrap(),
        0,
        "hub default 3.0.0\n",
        "",
    );
    hold.release();
    let result = update.finish().unwrap();
    check(
        &result,
        1,
        "workspace 1.0.0 -> 2.0.0 updated\nrunner 1.0.0 -> 2.0.0 updated\n",
        "winter: cannot update hub 2.0.0: hub default changed; inspect `winter list hub` and retry\n",
    );
    assert_eq!(
        fs::read_to_string(launcher.user()).unwrap(),
        "[versions]\nworkspace = \"2.0.0\"\nhub = \"3.0.0\"\nrunner = \"2.0.0\"\n"
    );
    assert_eq!(launcher.source.count(&path), 1);
    assert_requests(
        &launcher,
        &[FLEET, WORKSPACE, FLEET, FLEET],
        &[
            asset(FLEET, "runner", "1.0.0"),
            asset(WORKSPACE, "workspace", "2.0.0"),
            archive("2.0.0"),
            asset(FLEET, "runner", "2.0.0"),
        ],
    );
    for (role, version) in [
        ("workspace", "2.0.0"),
        ("hub", "2.0.0"),
        ("hub", "3.0.0"),
        ("runner", "1.0.0"),
        ("runner", "2.0.0"),
    ] {
        assert_entry(&launcher, role, version);
    }
}

#[test]
fn retirement_holds_entry_until_install_latest_can_publish() {
    let launcher = Launcher::new();
    launcher.publish(FLEET, "hub", &["2.0.0"], "hub");
    let config_lock = defaults_lock(&launcher);
    fs::create_dir_all(config_lock.parent().unwrap()).unwrap();
    let gate = launcher.path("tmp/release-config");
    let holder = lock_holder::hold_lock(&launcher.fixture, &config_lock, &gate);
    let retirement = start(launcher.call(Some(&[]), &["uninstall", "hub", "2.0.0"])).unwrap();
    let entry_lock = launcher.path(&format!(
        "cache/winter/versions/hub/2.0.0/{}.lock",
        winter_test_harness::HOST_TARGET
    ));
    wait_locked(&launcher, &entry_lock);
    let install = start(launcher.call(Some(&[]), &["install", "hub", "latest"])).unwrap();
    let checksum = format!("{}.sha256", archive("2.0.0"));
    let deadline = Instant::now() + WAIT;
    while launcher.source.count(&checksum) != 1 {
        assert!(
            Instant::now() < deadline,
            "install did not request its checksum"
        );
        std::thread::yield_now();
    }
    assert_eq!(launcher.source.count(&archive("2.0.0")), 0);
    fs::write(gate, "").unwrap();
    assert_eq!(holder.finish().unwrap().termination, Termination::Code(0));
    check(
        &retirement.finish().unwrap(),
        0,
        "hub 2.0.0 already-absent\n",
        "",
    );
    check(&install.finish().unwrap(), 0, "hub 2.0.0 fetched\n", "");
    assert_eq!(launcher.source.count(&archive("2.0.0")), 1);
    assert_eq!(launcher.source.requests().len(), 3);
    assert_requests(&launcher, &[FLEET], &[archive("2.0.0")]);
    assert!(!launcher.user().exists());
    check(
        &invoke(launcher.call(None, &["run", "hub", "2.0.0", "--", "probe"])).unwrap(),
        0,
        "hub 2.0.0 probe\n",
        "",
    );
    assert_entry(&launcher, "hub", "2.0.0");
}

#[test]
fn retirement_removes_the_entry_published_by_a_held_latest_install() {
    let launcher = Launcher::new();
    launcher.publish(FLEET, "hub", &["2.0.0"], "hub");
    let hold = hold_archive(&launcher, "2.0.0");
    let install = start(launcher.call(Some(&[]), &["install", "hub", "latest"])).unwrap();
    assert!(hold.wait_for_arrival(WAIT));
    let lock = launcher.path(&format!(
        "cache/winter/versions/hub/2.0.0/{}.lock",
        winter_test_harness::HOST_TARGET
    ));
    let entry = launcher.path(&format!(
        "cache/winter/versions/hub/2.0.0/{}",
        winter_test_harness::HOST_TARGET
    ));
    wait_locked(&launcher, &lock);
    assert!(!entry.exists());
    let config_lock = defaults_lock(&launcher);
    fs::create_dir_all(config_lock.parent().unwrap()).unwrap();
    let gate = launcher.path("tmp/retirement-release");
    let holder = lock_holder::hold_lock(&launcher.fixture, &config_lock, &gate);
    let retirement = start(launcher.call(None, &["uninstall", "hub", "2.0.0"])).unwrap();
    hold.release();
    check(&install.finish().unwrap(), 0, "hub 2.0.0 fetched\n", "");
    wait_locked(&launcher, &lock);
    wait_locked(&launcher, &entry);
    assert_entry(&launcher, "hub", "2.0.0");
    fs::write(gate, "").unwrap();
    assert_eq!(holder.finish().unwrap().termination, Termination::Code(0));
    check(&retirement.finish().unwrap(), 0, "hub 2.0.0 removed\n", "");
    assert!(!entry.exists());
    assert!(!launcher.user().exists());
    assert_eq!(launcher.source.count(&archive("2.0.0")), 1);
    assert_eq!(
        launcher
            .source
            .count(&format!("{}.sha256", archive("2.0.0"))),
        1
    );
    assert_eq!(launcher.source.requests().len(), 3);
    assert_requests(&launcher, &[FLEET], &[archive("2.0.0")]);
}
