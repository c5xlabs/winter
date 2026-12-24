//! Ordinary `winter <role>` against the built launcher: a missing selected release fetched
//! from the official repository, a first use saved as the user default before the component
//! runs, and offline refusals that name their own recovery.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};

use winter_platform::Role;
use winter_test_harness::{
    ArchiveVariant, CollectionPage, FixtureReleaseSource, HOST_TARGET, Invocation, Observation,
    OnlineInput, ReleaseRow, RequestKind, RuntimeFixture, StandIn, Termination,
    build_fixture_archive, invoke, online_invocation, write_cached_component,
};

use super::{Inputs, inputs, isolated};

const ROLES: [(&str, &str); 3] = [
    ("workspace", "c5xlabs/winter-workspace"),
    ("hub", "c5xlabs/winter-fleet"),
    ("runner", "c5xlabs/winter-fleet"),
];
const FLEET: &str = "c5xlabs/winter-fleet";
const FORK: &str = "example/fleet-fork";

/// A stand-in that names its label and arguments, lists every descriptor above the standard
/// three it inherited, and exits `$WINTER_FIXTURE_EXIT` or 0.
fn script(label: &str) -> String {
    format!(
        "#!/bin/sh\nfds=; for n in 3 4 5 6 7 8 9; do [ -e /dev/fd/$n ] && fds=\"$fds $n\"; done\n\
         echo \"{label} $*\"\n[ -z \"$fds\" ] || echo \"leaked$fds\" >&2\n\
         exit \"${{WINTER_FIXTURE_EXIT:-0}}\"\n"
    )
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub(super) struct Launcher {
    pub(super) input: Inputs,
    pub(super) fixture: RuntimeFixture,
    pub(super) source: FixtureReleaseSource,
}

impl Launcher {
    pub(super) fn new() -> Self {
        Self {
            input: inputs(),
            fixture: isolated(),
            source: FixtureReleaseSource::new().unwrap(),
        }
    }

    fn executable(role: &str) -> String {
        format!("winter-{role}")
    }

    /// Publishes `role` at each version in `repo`, labelled `label <version>`, and lists them
    /// as its whole release collection.
    pub(super) fn publish(&self, repo: &str, role: &str, versions: &[&str], label: &str) {
        let executable = Self::executable(role);
        let mut rows = Vec::new();
        for version in versions {
            let body = script(&format!("{label} {version}"));
            let release = build_fixture_archive(
                &executable,
                HOST_TARGET,
                body.as_bytes(),
                ArchiveVariant::Valid,
            )
            .unwrap();
            self.source.add_asset(
                repo,
                version,
                &executable,
                HOST_TARGET,
                release.archive,
                release.checksum,
            );
            // A row of a shared repository lists the archive of every role released from it.
            let row = match role {
                "workspace" => {
                    ReleaseRow::new(&format!("v{version}")).uploaded(&executable, HOST_TARGET)
                }
                _ => ReleaseRow::new(&format!("v{version}"))
                    .uploaded("winter-hub", HOST_TARGET)
                    .uploaded("winter-runner", HOST_TARGET),
            };
            rows.push(row);
        }
        self.source
            .set_collection(repo, vec![CollectionPage::rows(&rows)]);
    }

    pub(super) fn call(&self, online: Option<&[OnlineInput]>, args: &[&str]) -> Invocation {
        let mut call = match online {
            Some(inputs) => online_invocation(&self.fixture, &self.input.cli, &self.source, inputs),
            None => {
                let mut call = self.fixture.invocation(&self.input.cli);
                call.env.insert("WINTER_OFFLINE".into(), "1".into());
                call
            }
        };
        call.args = args.iter().map(OsString::from).collect();
        call
    }

    pub(super) fn run(&self, online: Option<&[OnlineInput]>, args: &[&str]) -> Observation {
        invoke(self.call(online, args)).unwrap()
    }

    pub(super) fn path(&self, name: &str) -> PathBuf {
        self.fixture.path().join(name)
    }

    pub(super) fn user(&self) -> PathBuf {
        self.path("config/winter/config.toml")
    }

    pub(super) fn write(&self, name: &str, content: &str) -> PathBuf {
        let file = self.path(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, content).unwrap();
        file
    }

    fn entry(&self, home: &Path, role: &str, version: &str) -> PathBuf {
        home.join("winter/versions")
            .join(role)
            .join(version)
            .join(HOST_TARGET)
    }

    fn collections(&self) -> usize {
        self.source
            .requests()
            .iter()
            .filter(|request| request.kind == RequestKind::Collection)
            .count()
    }
}

fn exited(result: &Observation, code: i32, stdout: &str) -> String {
    let stderr = text(&result.stderr);
    assert_eq!(result.termination, Termination::Code(code), "{stderr}");
    assert_eq!(text(&result.stdout), stdout, "{stderr}");
    assert!(!stderr.contains("leaked"), "{stderr}");
    stderr
}

#[test]
fn each_group_fetches_its_missing_selection_and_runs_the_original_invocation() {
    for (role, repo) in ROLES {
        let mut kinds = vec!["directory", "default"];
        if role == "workspace" {
            kinds.push("pin");
        }
        for kind in kinds {
            let launcher = Launcher::new();
            launcher.publish(repo, role, &["1.0.0", "2.0.0"], "official");
            let selection = format!("[versions]\n{role} = \"1.0.0\"\n");
            let file = match kind {
                "directory" => launcher.write("cwd/.winterrc", &selection),
                "pin" => launcher.write("cwd/.winter/config.toml", &selection),
                _ => launcher.write("config/winter/config.toml", &selection),
            };

            let result = launcher.run(Some(&[]), &[role, "--help", "a b", "--offline"]);
            let stderr = exited(&result, 0, "official 1.0.0 --help a b --offline\n");
            assert!(stderr.is_empty(), "{role} {kind}: {stderr}");
            assert_eq!(launcher.collections(), 0, "{role} {kind}");
            for request in launcher.source.requests() {
                assert!(request.path.contains("/v1.0.0/"), "{request:?}");
            }
            assert_eq!(fs::read_to_string(&file).unwrap(), selection);
            if kind != "default" {
                assert!(!launcher.user().exists(), "{role} {kind}");
            }

            let requests = launcher.source.requests().len();
            let result = launcher.run(None, &[role, "--help"]);
            exited(&result, 0, "official 1.0.0 --help\n");
            assert_eq!(launcher.source.requests().len(), requests);
        }
    }
}

#[test]
fn help_hands_the_selected_tool_its_command_with_help_appended() {
    let launcher = Launcher::new();
    launcher.publish(FLEET, "hub", &["1.0.0"], "official");
    launcher.write("cwd/.winterrc", "[versions]\nhub = \"1.0.0\"\n");
    let result = launcher.run(Some(&[]), &["help", "hub", "chunk"]);
    let stderr = exited(&result, 0, "official 1.0.0 chunk --help\n");
    assert!(stderr.is_empty(), "{stderr}");
}

#[test]
fn offline_misses_and_unselected_calls_exit_127_with_distinct_hints() {
    for (role, repo) in ROLES {
        let launcher = Launcher::new();
        launcher.publish(repo, role, &["1.0.0"], "official");
        // A cached but unselected release is never guessed.
        write_cached_component(&launcher.path("cache"), role, "0.9.0", StandIn::Script(""))
            .unwrap();
        let use_hint =
            format!("winter: select an installed version with `winter use {role} <version>`\n");
        let install_hint =
            format!("`winter install {role} 1.0.0` without --offline or WINTER_OFFLINE");
        for flag in [true, false] {
            let args: Vec<&str> = flag
                .then_some("--offline")
                .into_iter()
                .chain([role])
                .collect();
            let mut call = launcher.call(Some(&[]), &args);
            if !flag {
                call.env.insert("WINTER_OFFLINE".into(), "1".into());
            }
            let stderr = exited(&invoke(call).unwrap(), 127, "");
            assert!(stderr.contains("no version is selected"), "{stderr}");
            assert!(stderr.ends_with(&use_hint), "{stderr}");
            assert!(!stderr.contains("winter install"), "{stderr}");
        }
        let rc = format!("[versions]\n{role} = \"1.0.0\"\n");
        launcher.write("cwd/.winterrc", &rc);
        let stderr = exited(&launcher.run(None, &[role]), 127, "");
        assert!(stderr.contains("is not cached"), "{stderr}");
        assert!(stderr.contains(&install_hint), "{stderr}");
        assert!(!stderr.contains("winter use"), "{stderr}");
        assert!(launcher.source.requests().is_empty(), "{role}");
        assert!(!launcher.user().exists());
        assert!(
            !launcher
                .entry(&launcher.path("cache"), role, "1.0.0")
                .exists()
        );
    }
}

#[test]
fn first_use_saves_the_highest_stable_release_before_running_it_and_keeps_it() {
    let launcher = Launcher::new();
    launcher.publish(FLEET, "hub", &["1.0.0", "2.0.0", "3.0.0-rc.1"], "official");
    let saved = "winter: saved hub 2.0.0 as your default\n";

    let mut call = launcher.call(Some(&[]), &["hub", "x"]);
    call.env.insert("WINTER_FIXTURE_EXIT".into(), "3".into());
    let stderr = exited(&invoke(call).unwrap(), 3, "official 2.0.0 x\n");
    assert_eq!(stderr, saved);
    assert_eq!(
        fs::read_to_string(launcher.user()).unwrap(),
        "[versions]\nhub = \"2.0.0\"\n"
    );

    // A newer publication is ignored: the saved default runs without a request, also offline.
    launcher.publish(FLEET, "hub", &["1.0.0", "2.0.0", "2.1.0"], "official");
    let requests = launcher.source.requests().len();
    let stderr = exited(
        &launcher.run(Some(&[]), &["hub", "y"]),
        0,
        "official 2.0.0 y\n",
    );
    assert!(stderr.is_empty(), "{stderr}");
    exited(&launcher.run(None, &["hub"]), 0, "official 2.0.0 \n");
    assert_eq!(launcher.source.requests().len(), requests);

    // After a clear, the next first use chooses afresh and saves again.
    exited(
        &launcher.run(None, &["use", "hub", "--clear"]),
        0,
        "hub default cleared\n",
    );
    let stderr = exited(
        &launcher.run(Some(&[]), &["hub", "z"]),
        0,
        "official 2.1.0 z\n",
    );
    assert_eq!(stderr, "winter: saved hub 2.1.0 as your default\n");
    assert_eq!(
        fs::read_to_string(launcher.user()).unwrap(),
        "[versions]\nhub = \"2.1.0\"\n"
    );
    assert!(
        launcher
            .entry(&launcher.path("cache"), "hub", "2.0.0")
            .is_dir()
    );
}

#[test]
fn overrides_never_redirect_a_launch_and_the_offline_hint_fetches_the_official_build() {
    for value in [FORK, "not a repository"] {
        let launcher = Launcher::new();
        launcher.publish(FLEET, "hub", &["1.0.0", "2.0.0"], "official");
        launcher.publish(FORK, "hub", &["1.0.0", "2.0.0", "9.0.0"], "fork");
        let fork = [OnlineInput::ReleaseRepo(Role::Hub, value)];
        let cache = launcher.path("cache");
        let rehearsal = cache.join("winter/rehearsals").join(FORK);
        // A matching rehearsal entry outside the configured cache never satisfies a launch.
        write_cached_component(&rehearsal, "hub", "1.0.0", StandIn::Script("echo fork")).unwrap();

        // First discovery reads only the official collection and fetches the official build.
        let stderr = exited(&launcher.run(Some(&fork), &["hub"]), 0, "official 2.0.0 \n");
        assert_eq!(
            stderr, "winter: saved hub 2.0.0 as your default\n",
            "{value}"
        );

        // A missing selected release is fetched from the official repository too.
        launcher.write("cwd/.winterrc", "[versions]\nhub = \"1.0.0\"\n");
        let mut offline = launcher.call(Some(&fork), &["--offline", "hub"]);
        offline.env.insert("WINTER_OFFLINE".into(), "1".into());
        let stderr = exited(&invoke(offline).unwrap(), 127, "");
        assert!(
            stderr.contains(
                "`env -u WINTER_HUB_RELEASE_REPO winter install hub 1.0.0` without --offline"
            ),
            "{value}: {stderr}"
        );
        exited(&launcher.run(Some(&fork), &["hub"]), 0, "official 1.0.0 \n");

        for request in launcher.source.requests() {
            assert_eq!(
                request.repository.as_deref(),
                Some(FLEET),
                "{}",
                request.path
            );
        }
        assert!(!rehearsal.join("winter/versions/hub/2.0.0").exists());
        assert!(launcher.entry(&cache, "hub", "1.0.0").is_dir());
    }
}
