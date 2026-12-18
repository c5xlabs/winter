//! `winter current` against the built launcher: one row per role that agrees with dispatch and
//! the local listing, offline and online, without contacting a release source or writing.

use std::fs;

use winter_test_harness::{Observation, StandIn, Termination, invoke, write_cached_component};

use super::clean;
use super::first_launch::Launcher;

const FLEET: &str = "c5xlabs/winter-fleet";
const FIRST_USE: &str = "(first online run resolves latest stable)";

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn exited(result: &Observation, code: i32) -> (String, String) {
    let stderr = text(&result.stderr);
    assert_eq!(result.termination, Termination::Code(code), "{stderr}");
    (text(&result.stdout), stderr)
}

/// `current` from `dir` under the fixture, offline and then online, which must agree; the online
/// call makes no request.
fn current(launcher: &Launcher, dir: &str, code: i32) -> (String, String) {
    let mut seen = Vec::new();
    for online in [None, Some(&[][..])] {
        let mut call = launcher.call(online, &["current"]);
        call.cwd = launcher.path(dir);
        seen.push(exited(&invoke(call).unwrap(), code));
    }
    assert_eq!(seen[0], seen[1]);
    assert!(launcher.source.requests().is_empty());
    seen.remove(0)
}

#[test]
fn an_empty_tree_stays_empty_and_describes_first_online_use() {
    let launcher = Launcher::new();
    let (stdout, stderr) = current(&launcher, "cwd", 0);
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(
        stdout,
        format!(
            "workspace - unselected {FIRST_USE}\nhub - unselected {FIRST_USE}\n\
             runner - unselected {FIRST_USE}\n"
        )
    );
    clean(&launcher.fixture);
}

#[test]
fn pins_and_ancestor_choices_win_over_a_hidden_malformed_default_as_dispatch_and_list_see_them() {
    let launcher = Launcher::new();
    let cache = launcher.path("cache");
    let process = StandIn::Copy(&launcher.input.process_fixture);
    write_cached_component(&cache, "workspace", "1.9.0", process).unwrap();
    write_cached_component(&cache, "runner", "3.0.0", process).unwrap();
    let pin = launcher.write(
        "cwd/sub/.winter/config.toml",
        "[versions]\nworkspace = \"1.9.0\"\n",
    );
    let near = launcher.write("cwd/sub/.winterrc", "[versions]\nhub = \"2.1.0\"\n");
    let far = launcher.write(
        "cwd/.winterrc",
        "[versions]\nhub = \"2.0.0\"\nrunner = \"3.0.0\"\n",
    );
    launcher.write("config/winter/config.toml", "not toml");

    let (stdout, stderr) = current(&launcher, "cwd/sub", 0);
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(
        stdout,
        format!(
            "workspace 1.9.0 pin {} installed\nhub 2.1.0 directory {} missing\n\
             runner 3.0.0 directory {} installed\n",
            pin.display(),
            near.display(),
            far.display()
        )
    );

    // The same winners as dispatch: `which` names the cached runner and refuses the missing hub.
    let mut which = launcher.call(None, &["which", "runner"]);
    which.cwd = launcher.path("cwd/sub");
    let (path, _) = exited(&invoke(which).unwrap(), 0);
    assert!(path.contains("/runner/3.0.0/"), "{path}");
    let mut which = launcher.call(None, &["which", "hub"]);
    which.cwd = launcher.path("cwd/sub");
    let (_, stderr) = exited(&invoke(which).unwrap(), 1);
    assert!(
        stderr.contains(&format!("hub 2.1.0 (from {})", near.display())),
        "{stderr}"
    );
    let mut which = launcher.call(None, &["which", "workspace"]);
    which.cwd = launcher.path("cwd/sub");
    let (path, _) = exited(&invoke(which).unwrap(), 0);
    assert!(path.contains("/workspace/1.9.0/"), "{path}");

    // `list` needs the default too, so it refuses the malformed one that `current` never reads.
    let run = |online: Option<&[winter_test_harness::OnlineInput]>, args: &[&str], code| {
        let mut call = launcher.call(online, args);
        call.cwd = launcher.path("cwd/sub");
        exited(&invoke(call).unwrap(), code)
    };
    let (_, stderr) = run(None, &["list", "workspace"], 1);
    assert!(
        stderr.contains("cannot list workspace: invalid configuration"),
        "{stderr}"
    );

    // With a valid masked default, every listing selects what `current` reports.
    launcher.write(
        "config/winter/config.toml",
        "[versions]\nworkspace = \"1.10.0\"\nhub = \"1.0.0\"\nrunner = \"1.0.0\"\n",
    );
    let (masked, stderr) = current(&launcher, "cwd/sub", 0);
    assert!(stderr.is_empty(), "{stderr}");
    assert_eq!(masked, stdout);
    let rows: Vec<&str> = stdout.lines().collect();
    for online in [None, Some(&[][..])] {
        for (role, row) in ["workspace", "hub", "runner"].into_iter().zip(&rows) {
            let (listed, stderr) = run(online, &["list", role], 0);
            assert!(stderr.is_empty(), "{stderr}");
            // `<role> <version> <kind> <file> <state>` against
            // `<role> <version> <state>[ default] selected <kind> <file>`.
            let fields: Vec<&str> = row.split(' ').collect();
            let selected = listed
                .lines()
                .find(|line| line.contains(" selected "))
                .unwrap_or_else(|| panic!("{role}: {listed}"));
            assert!(
                selected.starts_with(&format!("{role} {} {} selected ", fields[1], fields[4])),
                "{selected} vs {row}"
            );
            assert!(
                selected.ends_with(&format!(" selected {} {}", fields[2], fields[3])),
                "{selected} vs {row}"
            );
        }
    }
    assert!(launcher.source.requests().is_empty());
}

#[test]
fn a_first_run_default_is_reported_as_the_listing_reports_it() {
    let launcher = Launcher::new();
    launcher.publish(FLEET, "hub", &["1.0.0", "2.0.0"], "official");
    let result = launcher.run(Some(&[]), &["hub"]);
    exited(&result, 0);
    let requests = launcher.source.requests().len();

    for online in [None, Some(&[][..])] {
        let (stdout, stderr) = exited(&launcher.run(online, &["current"]), 0);
        assert!(stderr.is_empty(), "{stderr}");
        assert_eq!(
            stdout,
            format!(
                "workspace - unselected {FIRST_USE}\nhub 2.0.0 default {} installed\n\
                 runner - unselected {FIRST_USE}\n",
                launcher.user().display()
            )
        );
        let (listed, _) = exited(&launcher.run(online, &["list", "hub"]), 0);
        assert_eq!(
            listed,
            format!(
                "hub 2.0.0 installed default selected default {}\n",
                launcher.user().display()
            )
        );
    }
    assert_eq!(launcher.source.requests().len(), requests);
}

#[test]
fn malformed_input_fails_every_role_it_reaches_and_never_suggests_latest() {
    let launcher = Launcher::new();
    let rc = launcher.write("cwd/.winterrc", "[versions]\nhub = 1\n");
    let (stdout, stderr) = current(&launcher, "cwd", 1);
    assert_eq!(
        stdout,
        "workspace - invalid\nhub - invalid\nrunner - invalid\n"
    );
    for role in ["workspace", "hub", "runner"] {
        assert!(
            stderr.contains(&format!(
                "winter: cannot inspect {role}: invalid configuration {}",
                rc.display()
            )),
            "{stderr}"
        );
    }
    assert!(
        !stderr.contains("latest") && !stdout.contains("latest"),
        "{stderr}"
    );
    assert!(!launcher.user().exists());
    assert_eq!(fs::read_dir(launcher.path("cache")).unwrap().count(), 0);
}
