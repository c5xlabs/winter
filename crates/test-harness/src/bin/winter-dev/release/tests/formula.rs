//! Tests of `scripts/release-formula.sh` and its fixture, against a stand-in `brew` and stand-in
//! archives, and of the formula `dist` generates. Real Homebrew runs only on the release runners.

use super::*;
use std::path::Path;
use std::process::Command;

const TARGETS: [&str; 4] = [
    "aarch64-apple-darwin",
    "aarch64-unknown-linux-musl",
    "x86_64-apple-darwin",
    "x86_64-unknown-linux-musl",
];
const OWN_TARGET: &str = "x86_64-unknown-linux-musl";

/// A stand-in `winter` executable. It logs its argv0 and arguments, and `fault` breaks one step.
fn stand_in(version: &str, fault: &str) -> String {
    let version_line = if fault == "version" {
        "echo 'winter 9.9.9'".to_owned()
    } else {
        format!("echo 'winter {version}'")
    };
    let help = if fault == "help-sample" {
        "echo 'Commands: sample'"
    } else {
        "echo 'Usage: winter'"
    };
    let sample = match fault {
        "sample-runs" => "exec \"$WINTER_DEV_SAMPLE_PATH\"",
        "sample-exit-zero" => "exit 0",
        "sample-runs-then-refuses" => "\"$WINTER_DEV_SAMPLE_PATH\"; exit 2",
        _ => "exit 2",
    };
    format!(
        "#!/bin/sh\necho \"argv0=$0 args=$*\" >> \"$STUB/winter.log\"\ncase \"$1\" in\n--version) {version_line} ;;\n--help) {help} ;;\nsample) {sample} ;;\n*) exit 2 ;;\nesac\n"
    )
}

/// One test's world: a stand-in `brew`, an archive directory, and the formula under test.
struct World {
    dir: tempfile::TempDir,
}

impl World {
    fn new() -> Self {
        let world = World { dir: scratch() };
        let stub = world.stub();
        fs::create_dir_all(stub.join("tap/Formula")).unwrap();
        fs::create_dir_all(world.dir.path().join("tmp")).unwrap();
        // `install` and `upgrade` unpack the first file:// archive of the tap's formula that exists
        // into the prefix, so a wrong rewrite fails the install. As on the runners, `upgrade` keeps the
        // installed version, `uninstall` removes only the newest one, and `untap` refuses while any is left.
        write_script(
            &stub.join("bin/brew"),
            "log=\"$STUB/log\"\n\
             echo \"$* HOMEBREW_NO_AUTO_UPDATE=$HOMEBREW_NO_AUTO_UPDATE HOMEBREW_NO_INSTALL_FROM_API=$HOMEBREW_NO_INSTALL_FROM_API HOMEBREW_CACHE=$HOMEBREW_CACHE XDG_CACHE_HOME=$XDG_CACHE_HOME\" >> \"$log\"\n\
             [ -e \"$STUB/fail-$1\" ] && { echo \"brew $1 failed\" >&2; exit 1; }\n\
             case \"$1\" in\n\
             --prefix) echo \"$STUB/prefix\" ;;\n\
             --repository) echo \"$STUB/tap\" ;;\n\
             tap-new) mkdir -p \"$STUB/tap/Formula\" ;;\n\
             install|upgrade)\n\
               cp \"$STUB/tap/Formula/winter.rb\" \"$STUB/$1.rb\"\n\
               for url in $(sed -n 's|^ *url \"file://\\(.*\\)\"|\\1|p' \"$STUB/tap/Formula/winter.rb\"); do\n\
                 [ -f \"$url\" ] || continue\n\
                 rm -rf \"$STUB/stage\"; mkdir -p \"$STUB/stage\" \"$STUB/prefix/bin\"\n\
                 tar -xJf \"$url\" -C \"$STUB/stage\" || exit 1\n\
                 cp \"$(find \"$STUB/stage\" -name winter -type f)\" \"$STUB/prefix/bin/winter\"\n\
                 : > \"$STUB/keg-$1\"\n\
                 exit 0\n\
               done\n\
               echo \"no archive on disk\" >&2; exit 1 ;;\n\
             uninstall)\n\
               rm -f \"$STUB/keg-upgrade\"\n\
               [ \"$2\" = --force ] && rm -f \"$STUB/keg-install\"\n\
               [ -e \"$STUB/keep-binary\" ] || rm -f \"$STUB/prefix/bin/winter\"\n\
               [ -e \"$STUB/remove-marker\" ] && rm -rf \"$XDG_CACHE_HOME/winter\"\n\
               exit 0 ;;\n\
             untap)\n\
               for keg in \"$STUB\"/keg-*; do\n\
                 [ -e \"$keg\" ] && { echo \"Refusing to untap\" >&2; exit 1; }\n\
               done\n\
               exit 0 ;;\n\
             esac\n",
        )
        .unwrap();
        world
    }
    fn stub(&self) -> PathBuf {
        self.dir.path().join("stub")
    }
    fn archives(&self) -> PathBuf {
        self.dir.path().join("archives")
    }
    fn flag(&self, name: &str) {
        fs::write(self.stub().join(name), "").unwrap();
    }
    /// A `.tar.xz` named for `target` holding `<name>/winter` with `script` as the executable.
    fn archive(&self, target: &str, script: &str) {
        let name = format!("winter-{target}");
        let stage = self.dir.path().join("stage").join(&name);
        fs::create_dir_all(&stage).unwrap();
        write_script(&stage.join("winter"), script).unwrap();
        fs::create_dir_all(self.archives()).unwrap();
        let tarball = self.archives().join(format!("{name}.tar.xz"));
        let status = Command::new("sh")
            .current_dir(self.dir.path().join("stage"))
            .arg("-c")
            .arg(format!(
                "tar -cf - '{name}' | xz -T1 > '{}'",
                tarball.display()
            ))
            .status()
            .unwrap();
        assert!(status.success());
    }
    /// The archives a passing run installs: only the running target's exists on disk.
    fn passing_archive(&self) {
        self.archive(OWN_TARGET, &stand_in("0.1.0", ""));
    }
    /// A formula shaped like the one `dist` generates, with `sha256` lines.
    fn formula(&self, body: &str) -> PathBuf {
        let path = self.dir.path().join("winter.rb");
        fs::write(&path, body).unwrap();
        path
    }
    fn generated_formula(&self) -> PathBuf {
        self.formula(&generated("v0.1.0", true))
    }
    fn run(&self, ci: Option<&str>, formula: &Path, tag: &str) -> Outcome {
        let stub = self.stub();
        let path = format!(
            "{}:{}",
            stub.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = isolated("bash", &crate::root(), self.dir.path());
        cmd.env("PATH", path)
            .env("STUB", &stub)
            .env("HOMEBREW_NO_INSTALL_FROM_API", "1")
            .env("TMPDIR", self.dir.path().join("tmp"));
        if let Some(ci) = ci {
            cmd.env("CI", ci);
        }
        let output = cmd
            .args(["scripts/release-formula.sh"])
            .arg(formula)
            .arg(self.archives())
            .arg(tag)
            .output()
            .unwrap();
        Outcome {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }
    fn ci(&self, formula: &Path) -> Outcome {
        self.run(Some("true"), formula, "v0.1.0")
    }
    /// Every brew call, subcommand first.
    fn calls(&self) -> Vec<String> {
        fs::read_to_string(self.stub().join("log"))
            .map(|log| log.lines().map(str::to_owned).collect())
            .unwrap_or_default()
    }
    /// The brew calls that change something, without their environment.
    fn mutations(&self) -> Vec<String> {
        self.calls()
            .iter()
            .filter(|call| !call.starts_with("--"))
            .map(|call| {
                call.split(" HOMEBREW_NO_AUTO_UPDATE")
                    .next()
                    .unwrap()
                    .to_owned()
            })
            .collect()
    }
}

/// A formula of the shape `dist` writes: four urls, each with a `sha256`.
fn generated(tag: &str, checksums: bool) -> String {
    let version = tag.trim_start_matches('v');
    let mut text = format!(
        "class Winter < Formula\n  desc \"Winter\"\n  homepage \"https://github.com/c5xlabs/winter\"\n  version \"{version}\"\n  license \"FSL-1.1-ALv2\"\n\n"
    );
    for (os, cpu, target) in [
        ("mac", "arm", TARGETS[0]),
        ("linux", "arm", TARGETS[1]),
        ("mac", "intel", TARGETS[2]),
        ("linux", "intel", TARGETS[3]),
    ] {
        text.push_str(&format!(
            "  on_{os} do\n    if Hardware::CPU.{cpu}?\n      url \"https://github.com/c5xlabs/winter/releases/download/{tag}/winter-{target}.tar.xz\"\n"
        ));
        if checksums {
            text.push_str(&format!("      sha256 \"{:064x}\"\n", target.len()));
        }
        text.push_str("    end\n  end\n");
    }
    text.push_str("\n  def install\n    bin.install \"winter\"\n  end\nend\n");
    text
}

impl Outcome {
    fn refused_with_no_brew_call(&self, world: &World) {
        assert_eq!(self.code, 1, "{}{}", self.stdout, self.stderr);
        assert_eq!(self.stdout.lines().count(), 1, "{}", self.stdout);
        assert!(
            self.stdout.starts_with("release-formula: refused: "),
            "{}",
            self.stdout
        );
        assert!(world.calls().is_empty(), "{:?}", world.calls());
    }
    /// Exit 1 whose last line names `step`.
    fn fails_at(&self, step: &str) {
        assert_eq!(self.code, 1, "{}{}", self.stdout, self.stderr);
        let last = self.stdout.lines().last().unwrap_or("");
        assert!(
            last.starts_with(&format!("release-formula: {step}: ")),
            "{step}: {}{}",
            self.stdout,
            self.stderr
        );
    }
}

#[test]
fn the_script_refuses_to_run_outside_ci_and_calls_no_brew() {
    for ci in [None, Some(""), Some("1"), Some("false")] {
        let world = World::new();
        world.passing_archive();
        let formula = world.generated_formula();
        world
            .run(ci, &formula, "v0.1.0")
            .refused_with_no_brew_call(&world);
    }
}

#[test]
fn a_passing_run_installs_upgrades_uninstalls_and_untaps_in_order_under_the_documented_environment()
{
    let world = World::new();
    world.passing_archive();
    let formula = world.generated_formula();
    let outcome = world.ci(&formula);
    assert_eq!(outcome.code, 0, "{}{}", outcome.stdout, outcome.stderr);
    assert!(outcome.stdout.is_empty(), "{}", outcome.stdout);
    let mutating: Vec<String> = world
        .mutations()
        .into_iter()
        .map(|call| call.split(" HOMEBREW").next().unwrap().to_owned())
        .collect();
    assert_eq!(
        mutating,
        [
            "tap-new --no-git local/throwaway",
            "install local/throwaway/winter",
            "upgrade local/throwaway/winter",
            "uninstall --force local/throwaway/winter",
            "untap local/throwaway",
        ]
    );
    let tmp = world.dir.path().join("tmp");
    for call in world.calls() {
        assert!(call.contains("HOMEBREW_NO_AUTO_UPDATE=1"), "{call}");
        // The script clears the value it inherits here.
        assert!(call.contains("HOMEBREW_NO_INSTALL_FROM_API= "), "{call}");
        let inside = |name: &str| {
            let value = call.split(&format!("{name}=")).nth(1).unwrap();
            let value = value.split(' ').next().unwrap();
            Path::new(value).starts_with(&tmp)
        };
        assert!(inside("HOMEBREW_CACHE"), "{call}");
        assert!(inside("XDG_CACHE_HOME"), "{call}");
    }
}

#[test]
fn the_upgrade_formula_has_every_url_under_the_archive_directory_and_every_other_line_unchanged() {
    let world = World::new();
    world.passing_archive();
    let formula = world.generated_formula();
    world.ci(&formula);
    let dir = world.archives();
    let original = fs::read_to_string(&formula).unwrap();
    let expected: Vec<String> = original
        .lines()
        .map(|line| match line.split_once("url \"") {
            Some((indent, rest)) => {
                let asset = rest.trim_end_matches('"').rsplit('/').next().unwrap();
                format!("{indent}url \"file://{}/{asset}\"", dir.display())
            }
            None => line.to_owned(),
        })
        .collect();
    let upgraded = fs::read_to_string(world.stub().join("upgrade.rb")).unwrap();
    assert_eq!(upgraded.lines().collect::<Vec<_>>(), expected);
    assert_eq!(upgraded.matches("file://").count(), 4);
    assert!(!upgraded.contains("url \"https"));
    assert_eq!(upgraded.matches("sha256").count(), 4);
}

#[test]
fn the_fixture_is_installed_before_the_upgrade() {
    let world = World::new();
    world.passing_archive();
    let formula = world.generated_formula();
    world.ci(&formula);
    let installed = fs::read_to_string(world.stub().join("install.rb")).unwrap();
    assert!(installed.contains("version \"0.0.1\""), "{installed}");
    assert!(installed.contains("release-formula-fixture/winter-0.0.1.tar.xz"));
}

#[test]
fn the_installed_executable_is_run_by_its_prefix_path_and_the_decoy_never_runs() {
    let world = World::new();
    world.passing_archive();
    let formula = world.generated_formula();
    assert_eq!(world.ci(&formula).code, 0);
    let log = fs::read_to_string(world.stub().join("winter.log")).unwrap();
    let prefixed = format!("argv0={}/prefix/bin/winter ", world.stub().display());
    assert!(!log.is_empty());
    assert!(log.lines().all(|l| l.starts_with(&prefixed)), "{log}");
    assert!(log.lines().any(|l| l.ends_with("args=sample")), "{log}");
    let marker_free = fs::read_dir(world.dir.path().join("tmp"))
        .unwrap()
        .all(|entry| !entry.unwrap().path().join("decoy/ran").exists());
    assert!(marker_free);
}

fn fails_with_no_brew_call_after(world: &World, step: &str, last_call: &str) {
    let formula = world.generated_formula();
    let outcome = world.ci(&formula);
    outcome.fails_at(step);
    let calls = world.mutations();
    let last = calls.last().unwrap();
    assert!(last.starts_with(last_call), "{calls:?}");
}

#[test]
fn each_step_stops_the_run_and_names_itself() {
    // (step, a brew subcommand to fail, a stand-in fault, the last brew call that may happen)
    let cases: [(&str, Option<&str>, &str, &str); 9] = [
        ("tap", Some("tap-new"), "", "tap-new"),
        ("fixture", Some("install"), "", "install"),
        ("upgrade", Some("upgrade"), "", "upgrade"),
        ("upgrade", None, "version", "upgrade"),
        ("help", None, "help-sample", "upgrade"),
        ("no-sample", None, "sample-exit-zero", "upgrade"),
        ("no-sample", None, "sample-runs", "upgrade"),
        ("no-sample", None, "sample-runs-then-refuses", "upgrade"),
        ("uninstall", Some("uninstall"), "", "uninstall"),
    ];
    for (step, brew, fault, last_call) in cases {
        let world = World::new();
        world.archive(OWN_TARGET, &stand_in("0.1.0", fault));
        if let Some(sub) = brew {
            world.flag(&format!("fail-{sub}"));
        }
        fails_with_no_brew_call_after(&world, step, last_call);
    }
}

#[test]
fn an_uninstall_that_leaves_the_executable_or_removes_the_marker_fails_uninstall() {
    for flag in ["keep-binary", "remove-marker"] {
        let world = World::new();
        world.passing_archive();
        world.flag(flag);
        fails_with_no_brew_call_after(&world, "uninstall", "uninstall");
    }
}

#[test]
fn a_failed_untap_is_the_last_step() {
    let world = World::new();
    world.passing_archive();
    world.flag("fail-untap");
    fails_with_no_brew_call_after(&world, "untap", "untap");
}

#[test]
fn a_formula_with_no_url_or_an_unchecked_url_fails_formula_before_any_upgrade() {
    let no_url = "class Winter < Formula\n  version \"0.1.0\"\nend\n";
    let missing_sum = generated("v0.1.0", false);
    let single_quoted = generated("v0.1.0", true).replace("url \"https", "url 'https");
    for body in [no_url.to_owned(), missing_sum, single_quoted] {
        let world = World::new();
        world.passing_archive();
        let formula = world.formula(&body);
        world.ci(&formula).fails_at("formula");
        let calls = world.mutations();
        assert!(calls.last().unwrap().starts_with("install"), "{calls:?}");
    }
}

#[test]
fn a_run_without_a_matching_archive_on_disk_fails_the_upgrade() {
    let world = World::new();
    fs::create_dir_all(world.archives()).unwrap();
    let formula = world.generated_formula();
    world.ci(&formula).fails_at("upgrade");
}

#[test]
fn a_wrong_argument_count_or_tag_is_a_usage_failure_with_no_brew_call() {
    let world = World::new();
    world.passing_archive();
    let formula = world.generated_formula();
    world.run(Some("true"), &formula, "0.1.0").fails_at("usage");
    assert!(world.calls().is_empty());
}

#[test]
fn the_fixture_archive_matches_the_fixture_formula() {
    let dir = crate::root().join("scripts/release-formula-fixture");
    let formula = fs::read_to_string(dir.join("winter.rb")).unwrap();
    let declared = formula
        .lines()
        .find_map(|l| l.trim().strip_prefix("sha256 \""))
        .unwrap()
        .trim_end_matches('"');
    let sum = Command::new("sha256sum")
        .arg(dir.join("winter-0.0.1.tar.xz"))
        .output()
        .unwrap();
    let sum = String::from_utf8(sum.stdout).unwrap();
    assert_eq!(sum.split_whitespace().next(), Some(declared));
    assert_eq!(formula.matches("url \"").count(), 1);
    assert!(formula.contains("url \"https://") && formula.contains("/winter-0.0.1.tar.xz\""));
    assert!(formula.contains("version \"0.0.1\""));
    assert!(formula.contains("license \"FSL-1.1-ALv2\""));
    let listing = Command::new("tar")
        .arg("-tJf")
        .arg(dir.join("winter-0.0.1.tar.xz"))
        .output()
        .unwrap();
    assert_eq!(String::from_utf8(listing.stdout).unwrap().trim(), "winter");
}

#[test]
fn the_fixture_stand_in_prints_its_version_and_rejects_everything_else() {
    let world = World::new();
    let dir = crate::root().join("scripts/release-formula-fixture");
    let status = Command::new("tar")
        .arg("-xJf")
        .arg(dir.join("winter-0.0.1.tar.xz"))
        .arg("-C")
        .arg(world.dir.path())
        .status()
        .unwrap();
    assert!(status.success());
    let run = |arg: &str| {
        Command::new(world.dir.path().join("winter"))
            .arg(arg)
            .output()
            .unwrap()
    };
    assert_eq!(run("--version").stdout, b"winter 0.0.1\n");
    assert_eq!(run("sample").status.code(), Some(2));
}

#[test]
fn the_generated_formula_declares_the_license_no_dependency_and_the_four_archives() {
    let dir = dist_scratch();
    let root = dir.path();
    for file in ["README.md", "LICENSE", "THIRD-PARTY-NOTICES.md"] {
        fs::copy(crate::root().join(file), root.join(file)).unwrap();
    }
    let tool = tools::preflight(root, Tool::Dist, &AtomicBool::new(false)).unwrap();
    let output = tools::dist(root, &tool)
        .args([
            "build",
            "--artifacts=global",
            &format!("--tag=v{}", workspace_version()),
        ])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let formula = fs::read_to_string(root.join("target/distrib/winter.rb")).unwrap();
    assert!(formula.contains("license \"FSL-1.1-ALv2\""), "{formula}");
    assert!(!formula.contains("depends_on"), "{formula}");
    for target in TARGETS {
        assert!(
            formula.contains(&format!("/winter-{target}.tar.xz\"")),
            "{target}: {formula}"
        );
    }
}
