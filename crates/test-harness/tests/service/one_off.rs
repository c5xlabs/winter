//! `winter run <role> <version> -- ...`: the built launcher runs exactly the named release,
//! fetching it from the official repository on a miss, whatever is selected, overridden or
//! cached elsewhere, and writes nothing outside the cache.

use winter_platform::Role;
use winter_test_harness::{HOST_TARGET, OnlineInput};

use super::install::{Installer, WORKSPACE};

const FORK: &str = "example/workspace-fork";

/// Selections that disagree with the named release or cannot be read at all.
fn conflicting(installer: &Installer) {
    installer.write(
        "cwd/.winter/config.toml",
        "[versions]\nworkspace = \"2.0.0\"\n",
    );
    installer.write("cwd/.winterrc", "[versions]\nworkspace = 1\n");
    installer.write("config/winter/config.toml", "not toml [\n");
}

#[test]
fn a_miss_is_fetched_once_against_any_selection_and_a_hit_requests_nothing() {
    for selected in [true, false] {
        let installer = Installer::new();
        installer.publish_labelled(WORKSPACE, "1.0.0", "winter-workspace", "official");
        installer.publish_labelled(WORKSPACE, "2.0.0", "winter-workspace", "selected");
        if selected {
            conflicting(&installer);
        }
        let run = ["run", "workspace", "1.0.0", "--", "hello"];

        let stderr = installer.expect(&run, 0, "official hello\n");
        assert!(stderr.is_empty(), "{stderr}");
        let requests = installer.source.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        for request in &requests {
            assert!(
                request
                    .path
                    .contains(&format!("{WORKSPACE}/releases/download/v1.0.0/")),
                "{request:?}"
            );
        }

        let stderr = installer.expect(&run, 0, "official hello\n");
        assert!(stderr.is_empty(), "{stderr}");
        let stderr = installer.expect(
            &["--offline", "run", "workspace", "1.0.0", "--"],
            0,
            "official \n",
        );
        assert!(stderr.is_empty(), "{stderr}");
        assert_eq!(installer.source.requests().len(), 2);
        // The drop check: every selection file, or its absence, is as it was written.
    }
}

#[test]
fn an_offline_miss_exits_127_naming_the_online_install_and_requests_nothing() {
    let installer = Installer::new();
    installer.publish(WORKSPACE, "1.0.0", "winter-workspace");
    conflicting(&installer);
    let expected =
        Installer::version_dir(&installer.cache(), "workspace", "1.0.0").join(HOST_TARGET);
    for inputs in [&[][..], &[OnlineInput::Offline("1")]] {
        let flag: &[&str] = if inputs.is_empty() {
            &["--offline"]
        } else {
            &[]
        };
        let arguments: Vec<&str> = flag
            .iter()
            .copied()
            .chain(["run", "workspace", "1.0.0", "--"])
            .collect();
        let stderr = installer.expect_with(inputs, &arguments, 127, "");
        assert_eq!(
            stderr,
            format!(
                "winter: cannot run workspace: version 1.0.0 (from command line) is not cached; \
                 expected {}\nwinter: run `winter install workspace 1.0.0` without --offline or \
                 WINTER_OFFLINE to fetch it\n",
                expected.display()
            )
        );
    }
    assert!(installer.source.requests().is_empty());
    assert!(!installer.cache().join("winter").exists());
}

#[test]
fn a_failed_acquisition_runs_nothing_else() {
    let installer = Installer::new();
    installer.publish_labelled(WORKSPACE, "2.0.0", "winter-workspace", "selected");
    conflicting(&installer);
    installer.expect(
        &["install", "workspace", "2.0.0"],
        0,
        "workspace 2.0.0 fetched\n",
    );

    let stderr = installer.expect(&["run", "workspace", "9.9.9", "--"], 126, "");
    assert_eq!(
        stderr,
        format!(
            "winter: cannot run workspace 9.9.9 (from command line): no release v9.9.9 in \
             {WORKSPACE}\n"
        )
    );
    let requests = installer.source.requests();
    assert!(requests.len() >= 2, "{requests:?}");
    assert!(
        requests[2..]
            .iter()
            .all(|request| request.path.contains("v9.9.9")),
        "{requests:?}"
    );
}

#[test]
fn an_override_is_ignored_and_a_miss_fetches_the_official_build() {
    for value in [FORK, "not a repository", ""] {
        let installer = Installer::new();
        installer.publish_labelled(WORKSPACE, "1.0.0", "winter-workspace", "official");
        installer.publish_labelled(FORK, "1.0.0", "winter-workspace", "fork");
        let inputs = [OnlineInput::ReleaseRepo(Role::Workspace, value)];

        let stderr = installer.expect_with(
            &inputs,
            &["run", "workspace", "1.0.0", "--", "x"],
            0,
            "official x\n",
        );
        assert!(stderr.is_empty(), "{value:?}: {stderr}");
        let requests = installer.source.requests();
        assert_eq!(requests.len(), 2, "{requests:?}");
        assert!(
            requests
                .iter()
                .all(|request| request.path.contains(WORKSPACE)),
            "{requests:?}"
        );
        assert!(
            !installer.cache().join("winter/rehearsals").exists(),
            "{value:?}"
        );
    }
}

#[test]
fn an_offline_run_in_the_rehearsal_home_runs_the_fork_or_nothing() {
    let installer = Installer::new();
    installer.publish_labelled(WORKSPACE, "1.0.0", "winter-workspace", "official");
    installer.publish_labelled(WORKSPACE, "2.0.0", "winter-workspace", "official");
    installer.publish_labelled(FORK, "1.0.0", "winter-workspace", "fork");
    installer.expect(
        &["install", "workspace", "1.0.0"],
        0,
        "workspace 1.0.0 fetched\n",
    );
    installer.expect(
        &["install", "workspace", "2.0.0"],
        0,
        "workspace 2.0.0 fetched\n",
    );
    let stderr = installer.expect_with(
        &[OnlineInput::ReleaseRepo(Role::Workspace, FORK)],
        &["install", "workspace", "1.0.0"],
        0,
        "workspace 1.0.0 fetched\n",
    );
    let home = installer.fork_home(FORK);
    assert!(
        stderr.contains(&format!("XDG_CACHE_HOME={}", home.display())),
        "{stderr}"
    );
    let requests = installer.source.requests().len();

    installer.expect_in(
        &home,
        &["--offline", "run", "workspace", "1.0.0", "--", "y"],
        0,
        "fork y\n",
    );
    let stderr = installer.expect_in(
        &home,
        &["--offline", "run", "workspace", "2.0.0", "--"],
        127,
        "",
    );
    let missing = Installer::version_dir(&home, "workspace", "2.0.0").join(HOST_TARGET);
    assert!(
        stderr.contains(&format!("expected {}", missing.display())),
        "{stderr}"
    );
    assert_eq!(installer.source.requests().len(), requests);
}
