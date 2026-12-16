//! The built launcher installing from a loopback fixture release source into an isolated cache.

use std::fs;
use std::os::unix::fs::symlink;
use std::path::PathBuf;

use winter_test_harness::{
    ArchiveVariant, FixtureReleaseSource, HOST_TARGET, Invocation, Observation, RuntimeFixture,
    Termination, build_fixture_archive, invoke,
};

use super::{Inputs, args, inputs, isolated};

const WORKSPACE: &str = "c5xlabs/winter-workspace";
const FLEET: &str = "c5xlabs/winter-fleet";
const SCRIPT: &[u8] = b"#!/bin/sh\necho \"stand-in workspace $*\"\n";

/// The launcher in a fresh tree, with both release bases at its own fixture source.
struct Installer {
    input: Inputs,
    fixture: RuntimeFixture,
    source: FixtureReleaseSource,
}

impl Installer {
    fn new() -> Self {
        Self {
            input: inputs(),
            fixture: isolated(),
            source: FixtureReleaseSource::new().unwrap(),
        }
    }

    /// Publishes `executable` at `version` in `repo`, running [`SCRIPT`].
    fn publish(&self, repo: &str, version: &str, executable: &str) {
        let release =
            build_fixture_archive(executable, HOST_TARGET, SCRIPT, ArchiveVariant::Valid).unwrap();
        self.source.add_asset(
            repo,
            version,
            executable,
            HOST_TARGET,
            release.archive,
            release.checksum,
        );
    }

    fn run(&self, arguments: &[&str], overrides: &[(&str, &str)]) -> Observation {
        let mut call = self.fixture.invocation(&self.input.cli);
        call.args = args(arguments);
        self.launch(call, overrides)
    }

    /// Runs `command` as a shell would, with the built launcher first on `PATH` as `winter`.
    fn shell(&self, command: &str, overrides: &[(&str, &str)]) -> Observation {
        let bin = self.fixture.path().join("bin");
        let launcher = bin.join("winter");
        if !launcher.exists() {
            symlink(&self.input.cli, launcher).unwrap();
        }
        let mut call = self.fixture.invocation("/bin/sh");
        call.args = args(&["-c", command]);
        let path = format!("{}:/usr/bin:/bin", bin.display());
        call.env.insert("PATH".into(), path.into());
        self.launch(call, overrides)
    }

    /// Runs `call` with both release bases at the fixture source and `overrides` added.
    fn launch(&self, mut call: Invocation, overrides: &[(&str, &str)]) -> Observation {
        for base in ["WINTER_RELEASE_DOWNLOAD_URL", "WINTER_RELEASE_API_URL"] {
            call.env
                .insert(base.into(), self.source.http_base.clone().into());
        }
        for (name, value) in overrides {
            call.env.insert((*name).into(), (*value).into());
        }
        invoke(call).unwrap()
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
        let result = self.run(arguments, overrides);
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

    fn write(&self, name: &str, content: &str) -> PathBuf {
        let file = self.fixture.path().join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, content).unwrap();
        file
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
