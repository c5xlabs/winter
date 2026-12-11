//! `scripts/release-smoke.sh` against archives packaged in a scratch directory. `docker` is a stub in
//! every case. `readelf`, `codesign` and `otool` are stubs only around stand-in executables; the cases
//! on a tool's native operating system run it for real against the production build or a real binary.

use super::workspace_version;
use crate::tests::{isolated, scratch};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::OnceLock;
use winter_test_harness::write_script;

const LINUX: &str = "x86_64-unknown-linux-musl";
const MACOS: &str = "aarch64-apple-darwin";
const TAG: &str = "v0.1.0";
const PAYLOAD: [&str; 4] = [
    "LICENSE",
    "THIRD-PARTY-NOTICES.md",
    "README.md",
    "CHANGELOG.md",
];

/// How a stand-in `winter` behaves.
struct Behavior {
    help_names_sample: bool,
    version: &'static str,
    sample_exit: i32,
}

const WELL_BEHAVED: Behavior = Behavior {
    help_names_sample: false,
    version: "winter 0.1.0",
    sample_exit: 2,
};

fn stand_in(b: &Behavior) -> String {
    let sample = if b.help_names_sample {
        "\n  sample  run the sample"
    } else {
        ""
    };
    format!(
        "#!/bin/sh\ncase \"$1\" in\n  --help) printf 'Usage: winter{sample}\\n' ;;\n  --version) echo '{}' ;;\n  sample) exit {} ;;\nesac\n",
        b.version, b.sample_exit
    )
}

/// The stub tools a fixture puts ahead of the real ones on `PATH`.
#[derive(Clone, Copy, Default)]
struct Stubs {
    readelf: bool,
    codesign: bool,
    otool: bool,
}

const ALL_STUBS: Stubs = Stubs {
    readelf: true,
    codesign: true,
    otool: true,
};

struct Fixture {
    dir: tempfile::TempDir,
    target: String,
    tag: String,
    stubs: Stubs,
}

impl Fixture {
    /// A staged `winter-<target>/` directory holding `exe` and the other four files.
    fn new(target: &str, exe: &Path, stubs: Stubs) -> Self {
        let fixture = Fixture {
            dir: scratch(),
            target: target.to_owned(),
            tag: TAG.to_owned(),
            stubs,
        };
        let stage = fixture.stage();
        fs::create_dir_all(&stage).unwrap();
        fs::copy(exe, stage.join("winter")).unwrap();
        for file in PAYLOAD {
            fs::write(stage.join(file), format!("{file}\n")).unwrap();
        }
        fs::create_dir_all(fixture.assets()).unwrap();
        fixture.install_stubs();
        fixture
    }
    fn with_script(target: &str, behavior: &Behavior) -> Self {
        let scratch = scratch();
        let exe = scratch.path().join("winter");
        write_script(&exe, &stand_in(behavior)).unwrap();
        Fixture::new(target, &exe, ALL_STUBS)
    }
    /// A fixture around the production build, tagged with the workspace version that build prints.
    fn with_production(target: &str, exe: &Path) -> Self {
        let mut fixture = Fixture::new(target, exe, Stubs::default());
        let version = workspace_version();
        fixture.set("docker-version", &format!("winter {version}\n"));
        fixture.tag = format!("v{version}");
        fixture
    }
    fn stage(&self) -> PathBuf {
        self.dir
            .path()
            .join("stage")
            .join(format!("winter-{}", self.target))
    }
    fn assets(&self) -> PathBuf {
        self.dir.path().join("assets")
    }
    fn stub(&self) -> PathBuf {
        self.dir.path().join("stub")
    }
    fn set(&self, file: &str, text: &str) {
        fs::write(self.stub().join(file), text).unwrap();
    }
    fn install_stubs(&self) {
        let stub = self.stub();
        fs::create_dir_all(&stub).unwrap();
        let dir = stub.display();
        self.set("docker-version", "winter 0.1.0\n");
        self.set("docker-help", "Usage: winter\n");
        write_script(
            &stub.join("bin-docker"),
            &format!(
                "stub='{dir}'\necho \"$*\" >>\"$stub/docker.log\"\nif [ -f \"$stub/docker-fails\" ]; then echo 'docker: boom' >&2; exit 125; fi\ncase \"$*\" in *--quiet*) ;; *) echo 'Unable to find image locally' >&2 ;; esac\ncase \"$*\" in *--version) cat \"$stub/docker-version\" ;; *--help) cat \"$stub/docker-help\" ;; esac\n"
            ),
        )
        .unwrap();
        let bin = stub.join("bin");
        fs::create_dir_all(&bin).unwrap();
        fs::rename(stub.join("bin-docker"), bin.join("docker")).unwrap();
        if self.stubs.readelf {
            write_script(
                &bin.join("readelf"),
                &format!(
                    "stub='{dir}'\ncase \"$1\" in\n  -d) echo 'Dynamic section at offset 0x1000 contains 1 entries:'\n     echo ' 0x000000000000001e (FLAGS)  PIE'\n     [ -f \"$stub/dynamic\" ] && echo ' 0x0000000000000001 (NEEDED)             Shared library: [libc.so.6]' ;;\n  -l) echo 'Program Headers:'\n     echo '  LOAD           0x0000000000000000 0x0000000000000000'\n     [ -f \"$stub/dynamic\" ] && echo '  INTERP         0x0000000000000318 0x0000000000000318' ;;\nesac\nexit 0\n"
                ),
            )
            .unwrap();
        }
        if self.stubs.codesign {
            write_script(
                &bin.join("codesign"),
                &format!(
                    "if [ -f '{dir}/unsigned' ]; then echo \"$2: code object is not signed at all\" >&2; exit 1; fi\nexit 0\n"
                ),
            )
            .unwrap();
        }
        if self.stubs.otool {
            self.set("minos", "15.0");
            write_script(
                &bin.join("otool"),
                &format!(
                    "echo 'Load command 9'\necho '      cmd LC_BUILD_VERSION'\necho \"      minos $(cat '{dir}/minos')\"\n"
                ),
            )
            .unwrap();
        }
    }
    /// Packs the staged directory as `name` and writes `<name>.sha256` for it.
    fn pack_as(&self, name: &str) {
        let archive = self.assets().join(name);
        let status = Command::new("tar")
            .arg("-cJf")
            .arg(&archive)
            .arg("-C")
            .arg(self.stage().parent().unwrap())
            .arg(self.stage().file_name().unwrap())
            .status()
            .unwrap();
        assert!(status.success());
        let sum = sha256(&archive);
        fs::write(
            self.assets().join(format!("{name}.sha256")),
            format!("{sum}  {name}\n"),
        )
        .unwrap();
    }
    fn pack(&self) -> &Self {
        self.pack_as(&format!("winter-{}.tar.xz", self.target));
        self
    }
    fn run(&self) -> Outcome {
        let path = format!(
            "{}:{}",
            self.stub().join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = isolated("bash", self.dir.path(), self.dir.path())
            .env("PATH", path)
            .arg(crate::root().join("scripts/release-smoke.sh"))
            .arg(self.assets())
            .arg(&self.target)
            .arg(&self.tag)
            .output()
            .unwrap();
        Outcome {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }
    fn docker_log(&self) -> String {
        fs::read_to_string(self.stub().join("docker.log")).unwrap_or_default()
    }
}

fn sha256(file: &Path) -> String {
    let output = Command::new("sha256sum")
        .arg(file)
        .output()
        .or_else(|_| {
            Command::new("shasum")
                .args(["-a", "256"])
                .arg(file)
                .output()
        })
        .unwrap();
    String::from_utf8(output.stdout).unwrap()[..64].to_owned()
}

struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Outcome {
    /// The check each failure line names, in order, for the fixture's target.
    fn failed(&self, target: &str) -> Vec<String> {
        let prefix = format!("release-smoke: {target}: ");
        self.stdout
            .lines()
            .map(|line| {
                line.strip_prefix(&prefix)
                    .and_then(|rest| rest.split_once(": "))
                    .unwrap_or_else(|| panic!("not a failure line: {line}\n{}", self.stderr))
                    .0
                    .to_owned()
            })
            .collect()
    }
    fn passes(&self) {
        assert_eq!(self.code, 0, "{}{}", self.stdout, self.stderr);
        assert!(self.stdout.is_empty(), "{}", self.stdout);
    }
    fn fails_only(&self, target: &str, check: &str, needle: &str) {
        assert_eq!(self.code, 1, "{}{}", self.stdout, self.stderr);
        let failed = self.failed(target);
        assert!(
            !failed.is_empty() && failed.iter().all(|c| c == check),
            "{failed:?}\n{}",
            self.stdout
        );
        assert!(self.stdout.contains(needle), "{needle}: {}", self.stdout);
    }
    fn names(&self, target: &str, check: &str) {
        assert_eq!(self.code, 1, "{}{}", self.stdout, self.stderr);
        assert!(
            self.failed(target).iter().any(|c| c == check),
            "{check}: {}",
            self.stdout
        );
    }
}

#[test]
fn a_well_formed_archive_passes_and_runs_in_both_containers() {
    for target in [LINUX, MACOS] {
        let fixture = Fixture::with_script(target, &WELL_BEHAVED);
        fixture.pack().run().passes();
        let log = fixture.docker_log();
        if target == LINUX {
            assert!(
                log.contains("alpine:3@sha256:") && log.contains("debian:oldstable-slim@sha256:"),
                "{log}"
            );
            assert!(
                log.lines()
                    .all(|l| l.contains("--network none") && l.contains(":/winter:ro")),
                "{log}"
            );
        } else {
            assert!(log.is_empty(), "{log}");
        }
    }
}

#[test]
fn a_checksum_mismatch_fails_checksum() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    fixture.pack();
    fs::write(
        fixture
            .assets()
            .join(format!("winter-{LINUX}.tar.xz.sha256")),
        format!("{}  x\n", "0".repeat(64)),
    )
    .unwrap();
    fixture.run().fails_only(LINUX, "checksum", "00000000");
}

#[test]
fn a_misnamed_archive_fails_layout() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    fixture.pack_as("winter-other.tar.xz");
    fixture.run().names(LINUX, "layout");
}

#[test]
fn an_archive_directory_with_the_wrong_name_fails_layout() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    let stage = fixture.stage();
    fs::rename(&stage, stage.with_file_name("winter-wrong")).unwrap();
    // Pack the renamed directory under the right asset name.
    let archive = fixture.assets().join(format!("winter-{LINUX}.tar.xz"));
    assert!(
        Command::new("tar")
            .arg("-cJf")
            .arg(&archive)
            .arg("-C")
            .arg(stage.parent().unwrap())
            .arg("winter-wrong")
            .status()
            .unwrap()
            .success()
    );
    fs::write(
        fixture
            .assets()
            .join(format!("winter-{LINUX}.tar.xz.sha256")),
        format!("{}  x\n", sha256(&archive)),
    )
    .unwrap();
    fixture.run().names(LINUX, "layout");
}

#[test]
fn an_extra_archive_entry_fails_layout() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    fs::write(fixture.stage().join("notes.txt"), "x").unwrap();
    fixture
        .pack()
        .run()
        .fails_only(LINUX, "layout", "notes.txt");
}

#[test]
fn a_missing_archive_entry_fails_layout() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    fs::remove_file(fixture.stage().join("LICENSE")).unwrap();
    fixture.pack().run().fails_only(LINUX, "layout", "LICENSE");
}

#[test]
fn a_file_from_the_sample_package_fails_layout_with_its_own_detail() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    fs::write(fixture.stage().join("winter-dev-sample"), "x").unwrap();
    fixture.pack().run().fails_only(
        LINUX,
        "layout",
        "winter-dev-sample, which belongs to a workspace package",
    );
}

#[test]
fn an_unsupported_target_fails_layout() {
    let fixture = Fixture::with_script("x86_64-pc-windows-msvc", &WELL_BEHAVED);
    fixture
        .pack()
        .run()
        .names("x86_64-pc-windows-msvc", "layout");
}

#[test]
fn help_naming_sample_fails_run() {
    let fixture = Fixture::with_script(
        LINUX,
        &Behavior {
            help_names_sample: true,
            ..WELL_BEHAVED
        },
    );
    fixture
        .pack()
        .run()
        .fails_only(LINUX, "run", "names a sample command");
}

#[test]
fn a_different_version_fails_run() {
    let fixture = Fixture::with_script(
        LINUX,
        &Behavior {
            version: "winter 0.2.0",
            ..WELL_BEHAVED
        },
    );
    fixture
        .pack()
        .run()
        .fails_only(LINUX, "run", "winter 0.2.0");
}

#[test]
fn a_sample_command_that_exits_zero_fails_no_sample() {
    let fixture = Fixture::with_script(
        LINUX,
        &Behavior {
            sample_exit: 0,
            ..WELL_BEHAVED
        },
    );
    fixture
        .pack()
        .run()
        .fails_only(LINUX, "no-sample", "exited 0");
}

#[test]
fn a_dynamically_linked_stand_in_fails_linux() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    fixture.set("dynamic", "");
    fixture
        .pack()
        .run()
        .fails_only(LINUX, "linux", "dynamically linked");
}

#[test]
fn a_container_failure_fails_linux_naming_the_image() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    fixture.set("docker-fails", "");
    let outcome = fixture.pack().run();
    outcome.fails_only(LINUX, "linux", "alpine:3@sha256:");
    outcome.fails_only(LINUX, "linux", "debian:oldstable-slim@sha256:");
}

#[test]
fn help_naming_sample_inside_a_container_fails_linux() {
    let fixture = Fixture::with_script(LINUX, &WELL_BEHAVED);
    fixture.set("docker-help", "Usage: winter\n  sample\n");
    fixture
        .pack()
        .run()
        .fails_only(LINUX, "linux", "names a sample command");
}

#[test]
fn an_unsigned_stand_in_fails_macos() {
    let fixture = Fixture::with_script(MACOS, &WELL_BEHAVED);
    fixture.set("unsigned", "");
    fixture
        .pack()
        .run()
        .fails_only(MACOS, "macos", "codesign -v failed");
}

#[test]
fn another_minimum_os_fails_macos() {
    let fixture = Fixture::with_script(MACOS, &WELL_BEHAVED);
    fixture.set("minos", "14.0");
    fixture.pack().run().fails_only(MACOS, "macos", "14.0");
}

#[test]
fn every_failing_check_reports_in_one_run() {
    let fixture = Fixture::with_script(
        LINUX,
        &Behavior {
            help_names_sample: true,
            version: "winter 9.9.9",
            sample_exit: 0,
        },
    );
    fixture.set("dynamic", "");
    fs::write(fixture.stage().join("extra"), "x").unwrap();
    fixture.pack();
    fs::write(
        fixture
            .assets()
            .join(format!("winter-{LINUX}.tar.xz.sha256")),
        "0".repeat(64),
    )
    .unwrap();
    let outcome = fixture.run();
    for check in ["checksum", "layout", "run", "no-sample", "linux"] {
        outcome.names(LINUX, check);
    }
}

#[test]
fn a_wrong_argument_count_prints_usage_and_exits_2() {
    let output = Command::new("bash")
        .arg(crate::root().join("scripts/release-smoke.sh"))
        .arg("only-one")
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("usage:"));
}

/// The release target the runner's production build is packaged for, and the executable of that build. It is
/// built once into its own target directory, so the tier's artifacts are untouched.
fn production() -> &'static (String, PathBuf) {
    static BUILD: OnceLock<(String, PathBuf)> = OnceLock::new();
    BUILD.get_or_init(|| {
        let arch = std::env::consts::ARCH;
        let (target, flag) = if cfg!(target_os = "macos") {
            (format!("{arch}-apple-darwin"), None)
        } else {
            let t = format!("{arch}-unknown-linux-musl");
            (t.clone(), Some(t))
        };
        let root = crate::root();
        let mut cmd = Command::new("cargo");
        cmd.current_dir(&root)
            .env(
                "CARGO_TARGET_DIR",
                root.join("target/verification/release-smoke"),
            )
            .args([
                "build",
                "--locked",
                "--offline",
                "--no-default-features",
                "-p",
                "winter",
                "--bin",
                "winter",
                "--message-format=json",
            ]);
        if let Some(t) = flag {
            cmd.args(["--target", &t]);
        }
        let output = cmd.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let exe = String::from_utf8(output.stdout)
            .unwrap()
            .lines()
            .filter_map(|l| serde_json::from_str::<serde_json::Value>(l).ok())
            .filter(|m| {
                m["reason"] == "compiler-artifact"
                    && m["target"]["name"] == "winter"
                    && m["target"]["kind"]
                        .as_array()
                        .is_some_and(|k| k.iter().any(|k| k == "bin"))
            })
            .filter_map(|m| m["executable"].as_str().map(PathBuf::from))
            .next()
            .expect("the production executable");
        (target, exe)
    })
}

#[test]
fn the_production_build_packaged_for_the_runner_passes() {
    let (target, exe) = production();
    // Only docker is stubbed; readelf, codesign and otool are the real tools.
    let fixture = Fixture::with_production(target, exe);
    fixture.pack().run().passes();
    #[cfg(not(target_os = "macos"))]
    assert!(fixture.docker_log().lines().count() >= 4);
    #[cfg(target_os = "macos")]
    assert!(fixture.docker_log().is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn a_real_dynamically_linked_executable_fails_linux() {
    let (target, _) = production();
    let fixture = Fixture::new(target, Path::new("/bin/true"), Stubs::default());
    fixture.pack().run().names(target, "linux");
}

#[cfg(target_os = "macos")]
#[test]
fn a_production_copy_without_its_signature_fails_macos() {
    let (target, exe) = production();
    let fixture = Fixture::with_production(target, exe);
    let copy = fixture.stage().join("winter");
    assert!(
        Command::new("codesign")
            .arg("--remove-signature")
            .arg(&copy)
            .status()
            .unwrap()
            .success()
    );
    fixture.pack().run().names(target, "macos");
}

#[cfg(target_os = "macos")]
#[test]
fn a_production_copy_with_another_minimum_os_fails_macos() {
    let (target, exe) = production();
    let fixture = Fixture::with_production(target, exe);
    let copy = fixture.stage().join("winter");
    let changed = fixture.dir.path().join("winter-14");
    assert!(
        Command::new("vtool")
            .args([
                "-set-build-version",
                "macos",
                "14.0",
                "14.0",
                "-replace",
                "-output"
            ])
            .arg(&changed)
            .arg(&copy)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("codesign")
            .args(["-f", "-s", "-"])
            .arg(&changed)
            .status()
            .unwrap()
            .success()
    );
    fs::copy(&changed, &copy).unwrap();
    fixture.pack().run().names(target, "macos");
}
