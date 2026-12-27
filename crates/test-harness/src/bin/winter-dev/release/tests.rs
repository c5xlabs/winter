//! Tests of the release tooling the driver gates: `scripts/release-check.sh` against fixture
//! repositories, the pinned `dist` against this checkout, and the workflow files' structure.

mod formula;

use super::*;
use crate::tests::{isolated, isolated_git, scratch};
use std::ffi::OsStr;
use std::fs;
use std::path::Path;
use std::path::PathBuf;
use winter_test_harness::write_script;
use yaml_rust2::{Yaml, YamlLoader};

mod smoke;

const CANDIDATE: &str = "v0.1.0-rc.1";
const STABLE: &str = "v0.1.0";

const JOBS: &str = r#"[dist]
plan-jobs = ["./release-check-plan"]
publish-jobs = ["./release-check", "./release-smoke", "./release-formula"]
post-announce-jobs = ["./release-verify", "./release-body"]
"#;

fn manifest(version: &str, extra: &str) -> String {
    format!(
        "[workspace]\nmembers = [\"crates/cli\"]\nresolver = \"3\"\n\n[workspace.package]\nversion = \"{version}\"\nedition = \"2024\"\n{extra}"
    )
}

fn lockfile(version: &str, registry: &str) -> String {
    format!(
        "version = 4\n\n[[package]]\nname = \"winter\"\nversion = \"{version}\"\n\n[[package]]\nname = \"serde\"\nversion = \"{registry}\"\nsource = \"registry+https://github.com/rust-lang/crates.io-index\"\n"
    )
}

/// A repository holding the real `release-check.sh`, in the state a release candidate is cut in.
/// The script runs with git isolated, and `gh` is a stub that reads `stub/`.
struct Repo {
    dir: tempfile::TempDir,
}

impl Repo {
    fn new() -> Self {
        let repo = Repo { dir: scratch() };
        fs::create_dir(repo.path()).unwrap();
        repo.git(&["init", "--quiet", "--template=", "--initial-branch=main"]);
        let real = crate::root();
        for file in ["rust-toolchain.toml", "scripts/release-check.sh"] {
            repo.write(file, &fs::read_to_string(real.join(file)).unwrap());
        }
        repo.versions("0.1.0-rc.1");
        repo.write("crates/cli/src/main.rs", "fn main() {}\n");
        repo.write("dist-workspace.toml", JOBS);
        repo.write("CHANGELOG.md", "# Changelog\n\n## 0.1.0\n\nFirst.\n");
        let stub = repo.dir.path().join("stub");
        fs::create_dir_all(stub.join("published")).unwrap();
        write_script(
            &stub.join("bin/gh"),
            &format!(
                "stub='{}'\nname=\"$3\"\nif [ -f \"$stub/published/$name\" ]; then\n  case \"$*\" in *--json*) cat \"$stub/published/$name\" ;; *) echo \"title: $name\" ;; esac\n  exit 0\nfi\nif [ -f \"$stub/error\" ]; then cat \"$stub/error\" >&2; exit 1; fi\necho 'release not found' >&2\nexit 1",
                stub.display()
            ),
        )
        .unwrap();
        repo
    }
    fn path(&self) -> PathBuf {
        self.dir.path().join("repo")
    }
    fn git(&self, args: &[&str]) -> String {
        let output = isolated_git(&self.path(), self.dir.path())
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap().trim().to_owned()
    }
    fn write(&self, path: &str, text: &str) {
        let path = self.path().join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path().join(path)).unwrap()
    }
    /// Sets the workspace version in the manifest, the lock and the package.
    fn versions(&self, version: &str) {
        self.write("Cargo.toml", &manifest(version, ""));
        self.write("Cargo.lock", &lockfile(version, "1.0.0"));
        self.write(
            "crates/cli/Cargo.toml",
            "[package]\nname = \"winter\"\nversion.workspace = true\nedition.workspace = true\n\n[[bin]]\nname = \"winter\"\npath = \"src/main.rs\"\n",
        );
    }
    fn commit(&self, message: &str) {
        self.git(&["add", "--all"]);
        self.git(&["commit", "--quiet", "--allow-empty", "-m", message]);
    }
    fn tag(&self, tag: &str) {
        self.git(&["tag", tag]);
    }
    /// What `gh release view --json` reports for `tag`.
    fn publish(&self, tag: &str, state: &str) {
        fs::write(self.dir.path().join("stub/published").join(tag), state).unwrap();
    }
    /// Commits the candidate state and tags it, then moves to the stable state.
    fn promote(&self) {
        self.commit("chore(release): v0.1.0-rc.1");
        self.tag(CANDIDATE);
        self.versions("0.1.0");
    }
    /// Runs the script for `tag`, which the pushed tag would already name: the current commit when
    /// the repository has no such tag yet.
    fn check(&self, tag: &str) -> Outcome {
        let exists = isolated_git(&self.path(), self.dir.path())
            .args([
                "rev-parse",
                "--quiet",
                "--verify",
                &format!("refs/tags/{tag}"),
            ])
            .output()
            .unwrap()
            .status
            .success();
        if !exists {
            self.tag(tag);
        }
        self.run(tag)
    }
    /// Runs the script for `tag` as it stands, tagged or not.
    fn run(&self, tag: &str) -> Outcome {
        let stub_bin = self.dir.path().join("stub/bin");
        let path = format!(
            "{}:{}",
            stub_bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let mut cmd = isolated("bash", &self.path(), self.dir.path());
        // Cargo and rustup find the pinned toolchain through the operator's directories.
        for key in ["HOME", "RUSTUP_HOME", "CARGO_HOME"] {
            if let Some(value) = std::env::var_os(key) {
                cmd.env(key, value);
            }
        }
        let output = cmd
            .env("PATH", path)
            .args(["scripts/release-check.sh", tag])
            .output()
            .unwrap();
        Outcome {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

struct Outcome {
    code: i32,
    stdout: String,
    stderr: String,
}

impl Outcome {
    /// The check each failure line names, in order.
    fn failed(&self) -> Vec<&str> {
        self.stdout
            .lines()
            .map(|line| {
                line.strip_prefix("release-check: ")
                    .and_then(|rest| rest.split_once(": "))
                    .unwrap_or_else(|| panic!("not a failure line: {line}\n{}", self.stderr))
                    .0
            })
            .collect()
    }
    fn passes(&self) {
        assert_eq!(self.code, 0, "{}{}", self.stdout, self.stderr);
        assert!(self.stdout.is_empty(), "{}", self.stdout);
    }
    fn fails_only(&self, checks: &[&str]) {
        assert_eq!(self.code, 1, "{}{}", self.stdout, self.stderr);
        assert_eq!(self.failed(), checks, "{}{}", self.stdout, self.stderr);
    }
    fn says(&self, needle: &str) {
        assert!(self.stdout.contains(needle), "{needle}: {}", self.stdout);
    }
}

#[test]
fn a_candidate_tag_passes() {
    let repo = Repo::new();
    repo.commit("chore(release): v0.1.0-rc.1");
    repo.check(CANDIDATE).passes();
}

#[test]
fn a_stable_tag_whose_diff_changes_only_versions_passes() {
    let repo = Repo::new();
    repo.promote();
    repo.publish(CANDIDATE, "false true");
    repo.commit("chore(release): v0.1.0");
    repo.check(STABLE).passes();
}

#[test]
fn a_malformed_tag_fails_tag_format_and_nothing_else() {
    let repo = Repo::new();
    repo.commit("c");
    for tag in ["v1", "0.1.0", "v01.0.0", "v0.1.0-rc.0", "v0.1.0-beta.1"] {
        let outcome = repo.check(tag);
        outcome.fails_only(&["tag-format"]);
        outcome.says(tag);
    }
}

#[test]
fn a_tag_that_disagrees_with_the_manifest_fails_version_agrees() {
    let repo = Repo::new();
    repo.commit("c");
    let outcome = repo.check("v0.1.0-rc.2");
    outcome.fails_only(&["version-agrees", "version-agrees"]);
    outcome.says("0.1.0-rc.1");
}

#[test]
fn a_missing_changelog_section_fails_notes_present() {
    let repo = Repo::new();
    repo.write("CHANGELOG.md", "# Changelog\n\n## 0.0.9\n\nOld.\n");
    repo.commit("c");
    let outcome = repo.check(CANDIDATE);
    outcome.fails_only(&["notes-present"]);
    outcome.says("## 0.1.0");
}

#[test]
fn a_leftover_unreleased_note_fails_notes_present() {
    let repo = Repo::new();
    repo.write("changes/unreleased/late.md", "---\nkind: fixed\n---\n\nx\n");
    repo.commit("c");
    let outcome = repo.check(CANDIDATE);
    outcome.fails_only(&["notes-present"]);
    outcome.says("late.md");
}

#[test]
fn a_stable_tag_with_no_candidate_fails_promotion() {
    let repo = Repo::new();
    repo.versions("0.1.0");
    repo.commit("c");
    repo.check(STABLE).fails_only(&["promotion"]);
}

#[test]
fn a_stable_diff_touching_a_source_file_fails_promotion() {
    let repo = Repo::new();
    repo.promote();
    repo.publish(CANDIDATE, "false true");
    repo.write("crates/cli/src/main.rs", "fn main() { println!(); }\n");
    repo.commit("c");
    let outcome = repo.check(STABLE);
    outcome.fails_only(&["promotion"]);
    outcome.says("crates/cli/src/main.rs");
}

#[test]
fn a_stable_diff_changing_more_than_the_version_fails_promotion() {
    let manifest_edit =
        |repo: &Repo| repo.write("Cargo.toml", &manifest("0.1.0", "license = \"MIT\"\n"));
    let lock_edit = |repo: &Repo| repo.write("Cargo.lock", &lockfile("0.1.0", "1.0.1"));
    for (edit, file) in [
        (&manifest_edit as &dyn Fn(&Repo), "Cargo.toml"),
        (&lock_edit, "Cargo.lock"),
    ] {
        let repo = Repo::new();
        repo.promote();
        repo.publish(CANDIDATE, "false true");
        edit(&repo);
        repo.commit("c");
        let outcome = repo.check(STABLE);
        outcome.fails_only(&["promotion"]);
        outcome.says(file);
    }
}

#[test]
fn an_untagged_stable_tag_fails_promotion_and_later_checks_still_run() {
    let repo = Repo::new();
    repo.promote();
    repo.publish(CANDIDATE, "false true");
    repo.commit("c");
    let outcome = repo.run(STABLE);
    outcome.fails_only(&["promotion"]);
    outcome.says("no local tag");
}

#[test]
fn an_unpublished_or_draft_candidate_fails_promotion() {
    for state in [None, Some("true true"), Some("false false")] {
        let repo = Repo::new();
        repo.promote();
        if let Some(state) = state {
            repo.publish(CANDIDATE, state);
        }
        repo.commit("c");
        repo.check(STABLE).fails_only(&["promotion"]);
    }
}

#[test]
fn promotion_judges_the_numerically_highest_candidate() {
    let repo = Repo::new();
    repo.commit("candidate");
    for n in ["v0.1.0-rc.2", "v0.1.0-rc.9", "v0.1.0-rc.10"] {
        repo.tag(n);
    }
    repo.versions("0.1.0");
    repo.commit("c");
    repo.publish("v0.1.0-rc.10", "false true");
    repo.check(STABLE).passes();
    // Were rc.9 judged the highest, it would be the unpublished one.
}

#[test]
fn a_tag_with_a_github_release_fails_not_published() {
    let repo = Repo::new();
    repo.commit("c");
    repo.publish(CANDIDATE, "false true");
    repo.check(CANDIDATE).fails_only(&["not-published"]);
}

#[test]
fn a_gh_failure_other_than_not_found_is_never_not_published() {
    let repo = Repo::new();
    repo.commit("c");
    fs::write(
        repo.dir.path().join("stub/error"),
        "HTTP 401: Bad credentials\n",
    )
    .unwrap();
    let outcome = repo.check(CANDIDATE);
    outcome.fails_only(&["not-published"]);
    outcome.says("HTTP 401");
}

#[test]
fn a_configuration_missing_a_required_job_fails_required_jobs() {
    for job in [
        "./release-check-plan",
        "./release-check",
        "./release-smoke",
        "./release-formula",
        "./release-verify",
        "./release-body",
    ] {
        let repo = Repo::new();
        repo.write(
            "dist-workspace.toml",
            &JOBS.replace(&format!("\"{job}\""), "\"./other\""),
        );
        repo.commit("c");
        let outcome = repo.check(CANDIDATE);
        outcome.fails_only(&["required-jobs"]);
        outcome.says(job);
    }
    let repo = Repo::new();
    repo.write("dist-workspace.toml", "[dist]\n");
    repo.commit("c");
    repo.check(CANDIDATE).fails_only(&["required-jobs"; 6]);
}

#[test]
fn a_homebrew_publish_job_fails_required_jobs() {
    let repo = Repo::new();
    repo.write(
        "dist-workspace.toml",
        &JOBS.replace(
            "\"./release-formula\"]",
            "\"./release-formula\", \"homebrew\"]",
        ),
    );
    repo.commit("c");
    let outcome = repo.check(CANDIDATE);
    outcome.fails_only(&["required-jobs"]);
    outcome.says("homebrew");
}

#[test]
fn job_arrays_may_span_lines_and_carry_comments() {
    let repo = Repo::new();
    repo.write(
        "dist-workspace.toml",
        "[dist]\nplan-jobs = [\n  \"./release-check-plan\", # stops early\n]\npublish-jobs = [\n  \"./release-check\",\n  \"./release-smoke\",\n  \"./release-formula\",\n]\npost-announce-jobs = [\"./release-verify\", \"./release-body\"]\n",
    );
    repo.commit("c");
    repo.check(CANDIDATE).passes();
}

#[test]
fn every_failing_check_reports_in_one_run() {
    let repo = Repo::new();
    repo.write("CHANGELOG.md", "");
    repo.write("dist-workspace.toml", "");
    repo.commit("c");
    repo.publish(CANDIDATE, "false true");
    let outcome = repo.check(CANDIDATE);
    outcome.fails_only(&[
        "notes-present",
        "not-published",
        "required-jobs",
        "required-jobs",
        "required-jobs",
        "required-jobs",
        "required-jobs",
        "required-jobs",
    ]);
    let _ = repo.read("CHANGELOG.md");
}

fn root_file(path: &str) -> String {
    fs::read_to_string(crate::root().join(path)).unwrap_or_else(|e| panic!("{path}: {e}"))
}

fn workflow(path: &str) -> Yaml {
    let mut docs = YamlLoader::load_from_str(&root_file(path)).unwrap();
    assert_eq!(docs.len(), 1, "{path}");
    docs.remove(0)
}

fn names(list: &Yaml) -> Vec<String> {
    match list {
        Yaml::Array(items) => items
            .iter()
            .map(|i| i.as_str().unwrap().to_owned())
            .collect(),
        Yaml::String(one) => vec![one.clone()],
        _ => Vec::new(),
    }
}

fn permission(job: &Yaml, scope: &str) -> Option<String> {
    job["permissions"][scope].as_str().map(str::to_owned)
}

#[test]
fn dist_plan_lists_the_four_archives_and_the_formula() {
    let root = crate::root();
    let tool = tools::preflight(&root, Tool::Dist, &AtomicBool::new(false)).unwrap();
    let version = workspace_version();
    let output = tools::dist(&root, &tool)
        .args(["plan", &format!("--tag=v{version}"), "--output-format=json"])
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let plan: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(plan["publish_prereleases"], true);
    let artifacts = plan["artifacts"].as_object().unwrap();
    let mut listed: Vec<&str> = artifacts.keys().map(String::as_str).collect();
    listed.sort();
    let mut expected = vec!["sha256.sum".to_owned(), "winter.rb".to_owned()];
    for target in [
        "aarch64-apple-darwin",
        "aarch64-unknown-linux-musl",
        "x86_64-apple-darwin",
        "x86_64-unknown-linux-musl",
    ] {
        expected.push(format!("winter-{target}.tar.xz"));
        expected.push(format!("winter-{target}.tar.xz.sha256"));
        let archive = &artifacts[&format!("winter-{target}.tar.xz")];
        let kinds: Vec<&str> = archive["assets"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|asset| asset["kind"].as_str())
            .collect();
        assert_eq!(
            kinds.iter().filter(|k| **k == "license").count(),
            1,
            "{target}: {kinds:?}"
        );
        assert!(
            kinds.contains(&"executable") && kinds.contains(&"readme"),
            "{target}: {kinds:?}"
        );
    }
    expected.sort();
    assert_eq!(listed, expected, "no source tarball and nothing else");
}

fn workspace_version() -> String {
    let manifest = root_file("Cargo.toml");
    let line = manifest
        .lines()
        .skip_while(|l| *l != "[workspace.package]")
        .find(|l| l.starts_with("version"))
        .unwrap();
    line.split('"').nth(1).unwrap().to_owned()
}

#[test]
fn the_generated_workflow_is_tag_only_and_attests_before_announcing() {
    let release = workflow(".github/workflows/release.yml");
    let triggers = &release["on"];
    assert!(
        triggers["pull_request"].is_badvalue(),
        "no pull_request trigger"
    );
    assert!(
        triggers["push"]["tags"]
            .as_vec()
            .is_some_and(|t| !t.is_empty())
    );
    assert!(triggers["push"]["branches"].is_badvalue());
    for job in ["plan", "build-global-artifacts", "host", "announce"] {
        assert_eq!(
            release["jobs"][job]["runs-on"].as_str(),
            Some("ubuntu-24.04"),
            "{job}"
        );
    }
    let announce = &release["jobs"]["announce"];
    assert_eq!(
        permission(announce, "attestations").as_deref(),
        Some("write")
    );
    assert_eq!(permission(announce, "id-token").as_deref(), Some("write"));
    assert_eq!(permission(announce, "contents").as_deref(), Some("write"));
    for job in [
        "custom-release-check",
        "custom-release-smoke",
        "custom-release-formula",
    ] {
        assert!(names(&announce["needs"]).contains(&job.to_owned()), "{job}");
    }
    let steps = announce["steps"].as_vec().unwrap();
    let attest = steps
        .iter()
        .position(|s| {
            s["uses"]
                .as_str()
                .is_some_and(|u| u.starts_with("actions/attest"))
        })
        .expect("an attest step");
    let create = steps
        .iter()
        .position(|s| {
            s["run"]
                .as_str()
                .is_some_and(|r| r.contains("gh release create"))
        })
        .expect("the release step");
    assert!(attest < create, "attest runs before the release exists");
    assert_eq!(
        steps[attest]["with"]["subject-path"]
            .as_str()
            .map(str::trim),
        Some("artifacts/*")
    );
    assert!(names(&release["jobs"]["custom-release-check-plan"]["needs"]).is_empty());
    assert!(
        names(&release["jobs"]["build-local-artifacts"]["needs"])
            .contains(&"custom-release-check-plan".to_owned())
    );
}

#[test]
fn the_called_release_workflows_hold_read_access_and_no_secret() {
    for (file, input) in [
        (".github/workflows/release-check-plan.yml", false),
        (".github/workflows/release-check.yml", true),
        (".github/workflows/release-smoke.yml", true),
        (".github/workflows/release-formula.yml", true),
    ] {
        let text = root_file(file);
        assert!(!text.contains("secrets."), "{file}");
        let called = workflow(file);
        assert_eq!(
            called["permissions"]["contents"].as_str(),
            Some("read"),
            "{file}"
        );
        let plan = &called["on"]["workflow_call"]["inputs"]["plan"];
        assert_eq!(!plan.is_badvalue(), input, "{file}");
        if input {
            assert_eq!(plan["required"].as_bool(), Some(true));
            assert_eq!(plan["type"].as_str(), Some("string"));
        }
    }
    let release = workflow(".github/workflows/release.yml");
    for (job, scope) in [
        ("custom-release-check-plan", "read"),
        ("custom-release-check", "read"),
        ("custom-release-smoke", "read"),
        ("custom-release-formula", "read"),
    ] {
        assert_eq!(
            permission(&release["jobs"][job], "contents").as_deref(),
            Some(scope),
            "{job}"
        );
    }
}

#[test]
fn the_smoke_matrix_runs_each_target_on_its_configured_runner() {
    let config = root_file("dist-workspace.toml");
    let mut configured: Vec<(String, String)> = config
        .lines()
        .skip_while(|l| *l != "[dist.github-custom-runners]")
        .skip(1)
        .take_while(|l| !l.starts_with('['))
        .filter_map(|l| l.split_once(" = "))
        .filter(|(target, _)| *target != "global")
        .map(|(target, runner)| (target.to_owned(), runner.trim_matches('"').to_owned()))
        .collect();
    let called = workflow(".github/workflows/release-smoke.yml");
    let mut matrix: Vec<(String, String)> =
        called["jobs"]["release-smoke"]["strategy"]["matrix"]["include"]
            .as_vec()
            .unwrap()
            .iter()
            .map(|e| {
                (
                    e["target"].as_str().unwrap().to_owned(),
                    e["runner"].as_str().unwrap().to_owned(),
                )
            })
            .collect();
    configured.sort();
    matrix.sort();
    assert_eq!(configured.len(), 4);
    assert_eq!(matrix, configured);
}

#[test]
fn every_script_a_workflow_runs_is_executable() {
    use std::os::unix::fs::PermissionsExt;
    let mut seen = 0;
    for entry in fs::read_dir(crate::root().join(".github/workflows")).unwrap() {
        let file = entry.unwrap().path();
        for line in fs::read_to_string(&file).unwrap().lines() {
            let Some((_, rest)) = line.split_once("run: ./scripts/") else {
                continue;
            };
            let script = rest.split_whitespace().next().unwrap();
            let path = crate::root().join("scripts").join(script);
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o111, 0o111, "{}: {script}", file.display());
            seen += 1;
        }
    }
    assert!(seen >= 6, "{seen}");
}

#[test]
fn check_runs_on_pull_requests_dispatch_and_only_master_or_release_pushes() {
    let check = workflow(".github/workflows/check.yml");
    assert!(!check["on"]["pull_request"].is_badvalue());
    assert!(!check["on"]["workflow_dispatch"].is_badvalue());
    let push = &check["on"]["push"];
    let branches = push["branches"].as_vec().unwrap();
    assert_eq!(branches.len(), 2);
    assert!(branches.iter().any(|b| b.as_str() == Some("master")));
    assert!(branches.iter().any(|b| b.as_str() == Some("release/**")));
    assert!(push["tags"].is_badvalue());
}

#[test]
fn the_check_workflow_holds_no_write_permission_and_no_secret() {
    let text = root_file(".github/workflows/check.yml");
    assert!(!text.contains("secrets."));
    let check = workflow(".github/workflows/check.yml");
    assert_eq!(check["permissions"]["contents"].as_str(), Some("read"));
    let Yaml::Hash(top) = &check["permissions"] else {
        panic!("permissions")
    };
    assert!(top.values().all(|v| v.as_str() == Some("read")));
    let Yaml::Hash(jobs) = &check["jobs"] else {
        panic!("jobs")
    };
    assert!(jobs.values().all(|job| job["permissions"].is_badvalue()));
}

#[test]
fn the_configuration_pin_agrees_with_dev_tools() {
    let pins = tools::read_pins(&crate::root()).unwrap();
    let config = root_file("dist-workspace.toml");
    let line = config
        .lines()
        .find(|l| l.starts_with("cargo-dist-version"))
        .unwrap();
    assert_eq!(line.split('"').nth(1), Some(pins.cargo_dist.as_str()));
}

/// A copy of the files `dist generate` reads, with the checkout's tool.
fn dist_scratch() -> tempfile::TempDir {
    let dir = scratch();
    let (real, p) = (crate::root(), dir.path());
    for file in [
        "Cargo.toml",
        "Cargo.lock",
        "dev-tools.env",
        "dist-workspace.toml",
        "rust-toolchain.toml",
        "dprint.json",
        ".github/workflows/release.yml",
        "crates/cli/Cargo.toml",
        "crates/cli/build.rs",
        "crates/platform/Cargo.toml",
        "crates/dev-sample/Cargo.toml",
        "crates/test-harness/Cargo.toml",
    ] {
        fs::create_dir_all(p.join(file).parent().unwrap()).unwrap();
        fs::copy(real.join(file), p.join(file)).unwrap();
    }
    for source in [
        "crates/cli/src/main.rs",
        "crates/platform/src/lib.rs",
        "crates/dev-sample/src/main.rs",
        "crates/test-harness/src/lib.rs",
    ] {
        fs::create_dir_all(p.join(source).parent().unwrap()).unwrap();
        fs::write(p.join(source), "").unwrap();
    }
    std::os::unix::fs::symlink(real.join(".tools"), p.join(".tools")).unwrap();
    dir
}

#[test]
fn generate_check_passes_an_unedited_copy_and_names_a_hand_edit() {
    let dir = dist_scratch();
    let cancel = AtomicBool::new(false);
    generate_check(dir.path(), &cancel).unwrap();
    let file = dir.path().join(WORKFLOW);
    let text = fs::read_to_string(&file).unwrap();
    fs::write(
        &file,
        text.replacen("name: Release", "name: Hand edited", 1),
    )
    .unwrap();
    let e = generate_check(dir.path(), &cancel).unwrap_err();
    assert!(e.contains(WORKFLOW) && e.contains(REGENERATE), "{e}");
}

#[test]
fn dprint_leaves_the_generated_workflow_untouched() {
    let dir = dist_scratch();
    let file = dir.path().join(WORKFLOW);
    let before = fs::read(&file).unwrap();
    let tool = tools::preflight(dir.path(), Tool::Dprint, &AtomicBool::new(false)).unwrap();
    let output = tools::dprint(dir.path(), &tool, "fmt").output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read(&file).unwrap(), before);
}

/// A body recorded from the pinned `dist` for this workspace's tag, so it carries the Homebrew hint.
const RECORDED_BODY: &str = r#"## Install winter 0.1.0

### Install prebuilt binaries via Homebrew

```sh
brew install c5xlabs/tap/winter
```

## Download winter 0.1.0

|  File  | Platform | Checksum |
|--------|----------|----------|
| [winter-aarch64-apple-darwin.tar.xz](https://github.com/c5xlabs/winter/releases/download/v0.1.0/winter-aarch64-apple-darwin.tar.xz) | Apple Silicon macOS | [checksum](https://github.com/c5xlabs/winter/releases/download/v0.1.0/winter-aarch64-apple-darwin.tar.xz.sha256) |
| [winter-x86_64-apple-darwin.tar.xz](https://github.com/c5xlabs/winter/releases/download/v0.1.0/winter-x86_64-apple-darwin.tar.xz) | Intel macOS | [checksum](https://github.com/c5xlabs/winter/releases/download/v0.1.0/winter-x86_64-apple-darwin.tar.xz.sha256) |
| [winter-aarch64-unknown-linux-musl.tar.xz](https://github.com/c5xlabs/winter/releases/download/v0.1.0/winter-aarch64-unknown-linux-musl.tar.xz) | ARM64 MUSL Linux | [checksum](https://github.com/c5xlabs/winter/releases/download/v0.1.0/winter-aarch64-unknown-linux-musl.tar.xz.sha256) |
| [winter-x86_64-unknown-linux-musl.tar.xz](https://github.com/c5xlabs/winter/releases/download/v0.1.0/winter-x86_64-unknown-linux-musl.tar.xz) | x64 MUSL Linux | [checksum](https://github.com/c5xlabs/winter/releases/download/v0.1.0/winter-x86_64-unknown-linux-musl.tar.xz.sha256) |

## Verifying GitHub Artifact Attestations

The artifacts in this release have attestations generated with GitHub Artifact Attestations. These can be verified by using the [GitHub CLI](https://cli.github.com/manual/gh_attestation_verify):
```sh
gh attestation verify <file-path of downloaded artifact> --repo c5xlabs/winter
```

You can also download the attestation from [GitHub](https://github.com/c5xlabs/winter/attestations) and verify against that directly:
```sh
gh attestation verify <file-path of downloaded artifact> --bundle <file-path of downloaded attestation> --repo c5xlabs/winter
```

"#;

const HOMEBREW_HINT: &str = "## Install winter 0.1.0\n\n### Install prebuilt binaries via Homebrew\n\n```sh\nbrew install c5xlabs/tap/winter\n```\n\n";

/// `release-body.sh` run with `gh` replaced by a stub that serves `body` and records every edit.
struct Body {
    dir: tempfile::TempDir,
}

struct BodyRun {
    status: Option<i32>,
    stdout: String,
    /// The body `gh release edit` was given, or `None` when it was never called.
    edited: Option<String>,
}

impl Body {
    fn new(body: &str) -> Self {
        let this = Body { dir: scratch() };
        let stub = this.dir.path().join("stub");
        fs::create_dir_all(&stub).unwrap();
        fs::write(stub.join("body"), body).unwrap();
        write_script(
            &stub.join("bin/gh"),
            &format!(
                "stub='{}'\ncase \"$1 $2\" in\n  'release view')\n    [ -f \"$stub/view-fails\" ] && {{ echo 'HTTP 502' >&2; exit 1; }}\n    cat \"$stub/body\" ;;\n  'release edit')\n    [ -f \"$stub/edit-fails\" ] && {{ echo 'HTTP 403' >&2; exit 1; }}\n    [ \"$4\" = --notes-file ] || exit 9\n    cp \"$5\" \"$stub/edited\" ;;\n  *) exit 9 ;;\nesac",
                stub.display()
            ),
        )
        .unwrap();
        this
    }
    fn fails(&self, step: &str) {
        fs::write(self.dir.path().join("stub").join(step), "").unwrap();
    }
    fn run(&self) -> BodyRun {
        let stub = self.dir.path().join("stub");
        let path = format!(
            "{}:{}",
            stub.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = isolated("bash", &crate::root(), self.dir.path())
            .env("PATH", path)
            .arg(crate::root().join("scripts/release-body.sh"))
            .arg("v0.1.0")
            .output()
            .unwrap();
        BodyRun {
            status: output.status.code(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            edited: fs::read_to_string(stub.join("edited")).ok(),
        }
    }
}

#[test]
fn release_body_removes_the_homebrew_hint_and_the_heading_it_leaves_empty() {
    assert!(RECORDED_BODY.starts_with(HOMEBREW_HINT));
    let run = Body::new(RECORDED_BODY).run();
    assert_eq!(run.status, Some(0), "{}", run.stdout);
    assert_eq!(
        run.edited.as_deref(),
        Some(&RECORDED_BODY[HOMEBREW_HINT.len()..])
    );
}

#[test]
fn release_body_keeps_the_install_heading_while_another_installer_remains() {
    let other = "### Install prebuilt binaries via shell script\n\n```sh\ncurl -LsSf https://example.invalid/winter-installer.sh | sh\n```\n\n";
    let before = RECORDED_BODY.replacen(
        "### Install prebuilt binaries via Homebrew",
        &format!("{other}### Install prebuilt binaries via Homebrew"),
        1,
    );
    let after = RECORDED_BODY.replacen(
        HOMEBREW_HINT,
        &format!("## Install winter 0.1.0\n\n{other}"),
        1,
    );
    let run = Body::new(&before).run();
    assert_eq!(run.status, Some(0), "{}", run.stdout);
    assert_eq!(run.edited.as_deref(), Some(after.as_str()));
}

#[test]
fn release_body_keeps_a_later_installer_after_the_hint() {
    let other =
        "### Install prebuilt binaries via shell script\n\n```sh\nsh winter-installer.sh\n```\n\n";
    let before = RECORDED_BODY.replacen("## Download", &format!("{other}## Download"), 1);
    let run = Body::new(&before).run();
    assert_eq!(run.status, Some(0), "{}", run.stdout);
    let edited = run.edited.unwrap();
    assert!(!edited.contains("Homebrew"), "{edited}");
    assert!(edited.starts_with(&format!("## Install winter 0.1.0\n\n{other}## Download")));
}

#[test]
fn release_body_leaves_a_hint_free_body_alone() {
    for body in [
        &RECORDED_BODY[HOMEBREW_HINT.len()..],
        "",
        "no trailing newline",
    ] {
        let run = Body::new(body).run();
        assert_eq!(run.status, Some(0), "{}", run.stdout);
        assert_eq!(run.edited, None, "{body:?}");
    }
}

#[test]
fn release_body_keeps_every_other_byte_including_line_endings_and_a_missing_final_newline() {
    let body = "intro\r\n\r\n## Install winter 0.1.0\r\n\r\n### Install prebuilt binaries via Homebrew\r\n\r\n```sh\r\n# not a heading\r\n```\r\n\r\n## Download\r\nlast";
    let run = Body::new(body).run();
    assert_eq!(run.status, Some(0), "{}", run.stdout);
    assert_eq!(
        run.edited.as_deref(),
        Some("intro\r\n\r\n## Download\r\nlast")
    );
}

#[test]
fn release_body_names_the_step_when_gh_fails() {
    let read = Body::new(RECORDED_BODY);
    read.fails("view-fails");
    let run = read.run();
    assert_eq!(run.status, Some(1));
    assert!(
        run.stdout.starts_with("release-body: read release body: "),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("HTTP 502"), "{}", run.stdout);
    let write = Body::new(RECORDED_BODY);
    write.fails("edit-fails");
    let run = write.run();
    assert_eq!(run.status, Some(1));
    assert!(
        run.stdout.starts_with("release-body: write release body: "),
        "{}",
        run.stdout
    );
    assert!(run.stdout.contains("HTTP 403"), "{}", run.stdout);
}

#[test]
fn the_release_body_job_alone_holds_write_access_and_no_secret() {
    let file = ".github/workflows/release-body.yml";
    assert!(!root_file(file).contains("secrets."));
    let called = workflow(file);
    assert_eq!(called["permissions"]["contents"].as_str(), Some("write"));
    assert_eq!(called["permissions"].as_hash().unwrap().len(), 1);
    assert_eq!(
        called["on"]["workflow_call"]["inputs"]["plan"]["required"].as_bool(),
        Some(true)
    );
    let release = workflow(".github/workflows/release.yml");
    let jobs = release["jobs"].as_hash().unwrap();
    for (name, job) in jobs {
        let name = name.as_str().unwrap();
        if !name.starts_with("custom-") {
            continue;
        }
        let expected = if name == "custom-release-body" {
            "write"
        } else {
            "read"
        };
        assert_eq!(
            permission(job, "contents").as_deref(),
            Some(expected),
            "{name}"
        );
        assert_eq!(job["permissions"].as_hash().unwrap().len(), 1, "{name}");
    }
    let body = &release["jobs"]["custom-release-body"];
    assert!(names(&body["needs"]).contains(&"announce".to_owned()));
}

const VERIFY_TAG: &str = "v0.1.0-rc.1";
const VERIFY_COMMIT: &str = "1111111111111111111111111111111111111111";
const TAG_OBJECT: &str = "3333333333333333333333333333333333333333";
const ARCHIVES: [&str; 2] = [
    "winter-x86_64-unknown-linux-musl.tar.xz",
    "winter-aarch64-apple-darwin.tar.xz",
];

// A version-manager shim may exist on PATH but not work with the fixture's isolated HOME.
fn usable_jq(path: &OsStr, home: &Path) -> Option<PathBuf> {
    usable_jq_with_timeout(path, home, std::time::Duration::from_secs(5))
}

fn usable_jq_with_timeout(
    path: &OsStr,
    home: &Path,
    timeout: std::time::Duration,
) -> Option<PathBuf> {
    std::env::split_paths(path).find_map(|dir| {
        let candidate = fs::canonicalize(dir).ok()?.join("jq");
        let mut command = isolated(candidate.to_str()?, home, home);
        command.args(["-n", "1"]);
        crate::run(
            &mut command,
            &std::sync::atomic::AtomicBool::new(false),
            timeout,
        )
        .ok()
        .filter(|output| output.status.success() && output.stdout == b"1\n")
        .map(|_| candidate)
    })
}

#[test]
fn release_verify_selects_jq_usable_with_isolated_home() {
    let dir = scratch();
    let bad = dir.path().join("bad");
    let good = dir.path().join("good");
    let alias = dir.path().join("good-alias");
    write_script(&bad.join("jq"), "[ \"$1\" = --version ] && exit 0\nexit 1").unwrap();
    write_script(
        &good.join("actual"),
        &format!(
            "[ \"$HOME\" = '{}' ] || exit 1\n[ \"${{0##*/}}\" = jq ] || exit 1\necho 1",
            dir.path().display()
        ),
    )
    .unwrap();
    std::os::unix::fs::symlink("actual", good.join("jq")).unwrap();
    std::os::unix::fs::symlink(&good, &alias).unwrap();
    let path = std::env::join_paths([&bad, &alias]).unwrap();
    assert_eq!(
        usable_jq(&path, dir.path()),
        Some(fs::canonicalize(&good).unwrap().join("jq"))
    );
    assert_eq!(usable_jq(bad.as_os_str(), dir.path()), None);
}

#[test]
fn release_verify_skips_a_hung_jq_candidate() {
    let dir = scratch();
    let hung = dir.path().join("hung");
    let good = dir.path().join("good");
    write_script(&hung.join("jq"), "exec sleep 30").unwrap();
    write_script(&good.join("jq"), "echo 1").unwrap();
    let path = std::env::join_paths([&hung, &good]).unwrap();
    assert_eq!(
        usable_jq_with_timeout(&path, dir.path(), std::time::Duration::from_millis(500)),
        Some(fs::canonicalize(good).unwrap().join("jq"))
    );
}

/// A stubbed published release for `release-verify.sh`: assets under `release/` that the script
/// downloads through `file://`, and `gh` and `git` stubs answering the attestation and tag lookups.
struct Published {
    dir: tempfile::TempDir,
}

impl Published {
    fn new() -> Self {
        let published = Published { dir: scratch() };
        let release = published.release();
        fs::create_dir_all(&release).unwrap();
        let stub = published.dir.path().join("stub");
        fs::create_dir_all(stub.join("unverified")).unwrap();
        for archive in ARCHIVES {
            published.asset(archive, &format!("archive {archive}\n"));
        }
        published.refresh();
        // `gh attestation verify <file> --repo R --format json`, answering from `stub/`.
        write_script(
            &stub.join("bin/gh"),
            &format!(
                "stub='{}'\nname=\"$(basename \"$3\")\"\nif [ -f \"$stub/unverified/$name\" ]; then echo 'verification failed' >&2; exit 1; fi\ncommit={VERIFY_COMMIT}\n[ -f \"$stub/commit/$name\" ] && commit=\"$(cat \"$stub/commit/$name\")\"\nworkflow=release.yml\n[ -f \"$stub/workflow/$name\" ] && workflow=\"$(cat \"$stub/workflow/$name\")\"\necho \"[{{\\\"verificationResult\\\":{{\\\"signature\\\":{{\\\"certificate\\\":{{\\\"sourceRepositoryDigest\\\":\\\"$commit\\\",\\\"buildSignerURI\\\":\\\"https://github.com/c5xlabs/winter/.github/workflows/$workflow@refs/tags/{VERIFY_TAG}\\\"}}}}}}}}]\"",
                stub.display()
            ),
        )
        .unwrap();
        write_script(
            &stub.join("bin/git"),
            &format!(
                "stub='{}'\nif [ -f \"$stub/annotated\" ]; then printf '{TAG_OBJECT}\\trefs/tags/{VERIFY_TAG}\\n{VERIFY_COMMIT}\\trefs/tags/{VERIFY_TAG}^{{}}\\n'; else printf '{VERIFY_COMMIT}\\trefs/tags/{VERIFY_TAG}\\n'; fi",
                stub.display()
            ),
        )
        .unwrap();
        published
    }
    fn release(&self) -> PathBuf {
        self.dir.path().join("release")
    }
    fn base(&self) -> String {
        format!("file://{}", self.release().display())
    }
    fn asset(&self, name: &str, text: &str) {
        fs::write(self.release().join(name), text).unwrap();
    }
    fn remove(&self, name: &str) {
        fs::remove_file(self.release().join(name)).unwrap();
    }
    fn sha(&self, name: &str) -> String {
        let output = std::process::Command::new("sha256sum")
            .arg(self.release().join(name))
            .output()
            .unwrap();
        String::from_utf8(output.stdout)
            .unwrap()
            .split_whitespace()
            .next()
            .unwrap()
            .to_owned()
    }
    /// Rewrites the checksums, the manifest and the formula to agree with the archives.
    fn refresh(&self) {
        let mut sums = String::new();
        let mut formula = String::from("class Winter < Formula\n");
        for archive in ARCHIVES {
            let sum = self.sha(archive);
            self.asset(&format!("{archive}.sha256"), &format!("{sum} *{archive}\n"));
            sums.push_str(&format!("{sum}  {archive}\n"));
            formula.push_str(&format!(
                "  url \"{}/{archive}\"\n  sha256 \"{sum}\"\n",
                self.base()
            ));
        }
        formula.push_str("end\n");
        self.asset("sha256.sum", &sums);
        self.asset("winter.rb", &formula);
        let mut artifacts = vec!["sha256.sum".to_owned(), "winter.rb".to_owned()];
        for archive in ARCHIVES {
            artifacts.push(archive.to_owned());
            artifacts.push(format!("{archive}.sha256"));
        }
        let listed: Vec<_> = artifacts.iter().map(|a| format!("\"{a}\":{{}}")).collect();
        self.asset(
            "dist-manifest.json",
            &format!("{{\"artifacts\":{{{}}}}}", listed.join(",")),
        );
    }
    fn mark(&self, dir: &str, name: &str, text: &str) {
        let path = self.dir.path().join("stub").join(dir);
        fs::create_dir_all(&path).unwrap();
        fs::write(path.join(name), text).unwrap();
    }
    fn run(&self) -> Outcome {
        let stub_bin = self.dir.path().join("stub/bin");
        let host_path = std::env::var_os("PATH").unwrap_or_default();
        let jq = usable_jq(&host_path, self.dir.path())
            .expect("release verification tests require jq usable with an isolated HOME");
        let jq_link = stub_bin.join("jq");
        if !jq_link.exists() {
            std::os::unix::fs::symlink(jq, jq_link).unwrap();
        }
        let path = format!(
            "{}:{}",
            stub_bin.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = isolated("bash", self.dir.path(), self.dir.path())
            .env("PATH", path)
            .env("GITHUB_REPOSITORY", "c5xlabs/winter")
            .env("RELEASE_VERIFY_DOWNLOAD_URL", self.base())
            .env("RELEASE_VERIFY_GIT_URL", "unused")
            .arg(crate::root().join("scripts/release-verify.sh"))
            .arg(VERIFY_TAG)
            .output()
            .unwrap();
        Outcome {
            code: output.status.code().unwrap(),
            stdout: String::from_utf8(output.stdout).unwrap(),
            stderr: String::from_utf8(output.stderr).unwrap(),
        }
    }
}

impl Outcome {
    /// The `release-verify:` failure lines, each as `check: detail`.
    fn verify_failures(&self) -> Vec<&str> {
        self.stdout
            .lines()
            .map(|line| {
                line.strip_prefix("release-verify: ")
                    .unwrap_or_else(|| panic!("not a failure line: {line}\n{}", self.stderr))
            })
            .collect()
    }
    fn verify_fails(&self, check: &str, detail: &str) {
        assert_eq!(self.code, 1, "{}{}", self.stdout, self.stderr);
        let lines = self.verify_failures();
        assert_eq!(lines.len(), 1, "{}{}", self.stdout, self.stderr);
        assert!(
            lines[0].starts_with(&format!("{check}: ")) && lines[0].contains(detail),
            "{check}/{detail}: {}",
            self.stdout
        );
    }
}

#[test]
fn a_release_whose_assets_checksums_attestations_and_formula_agree_passes() {
    Published::new().run().passes();
}

#[test]
fn a_missing_asset_fails_assets() {
    let release = Published::new();
    release.remove(ARCHIVES[0]);
    release.run().verify_fails("assets", ARCHIVES[0]);
}

#[test]
fn a_checksum_that_disagrees_with_its_sha256_asset_fails_assets() {
    let release = Published::new();
    release.asset(
        &format!("{}.sha256", ARCHIVES[0]),
        &format!("{} *{}\n", "0".repeat(64), ARCHIVES[0]),
    );
    release.run().verify_fails("assets", ".sha256 says");
}

#[test]
fn a_checksum_that_disagrees_with_its_sha256_sum_line_fails_assets() {
    let release = Published::new();
    release.asset(
        "sha256.sum",
        &format!(
            "{}  {}\n{}  {}\n",
            "0".repeat(64),
            ARCHIVES[0],
            release.sha(ARCHIVES[1]),
            ARCHIVES[1]
        ),
    );
    // The formula still carries the real checksum, so only the sha256.sum line is wrong.
    let outcome = release.run();
    assert_eq!(outcome.code, 1, "{}", outcome.stdout);
    assert!(
        outcome
            .verify_failures()
            .iter()
            .any(|l| l.starts_with("assets: ") && l.contains("sha256.sum says")),
        "{}",
        outcome.stdout
    );
}

#[test]
fn an_attestation_that_does_not_verify_fails_attestation() {
    let release = Published::new();
    release.mark("unverified", ARCHIVES[1], "");
    release
        .run()
        .verify_fails("attestation", &format!("{} does not verify", ARCHIVES[1]));
}

#[test]
fn an_attestation_naming_another_commit_fails_attestation() {
    let release = Published::new();
    release.mark("commit", "winter.rb", &"2".repeat(40));
    release.run().verify_fails(
        "attestation",
        "winter.rb is attested for a commit other than",
    );
}

#[test]
fn a_formula_url_outside_the_release_fails_formula() {
    let release = Published::new();
    let formula = fs::read_to_string(release.release().join("winter.rb")).unwrap();
    release.asset(
        "winter.rb",
        &formula.replacen(&release.base(), "https://example.invalid/elsewhere", 1),
    );
    release
        .run()
        .verify_fails("formula", "outside the release's assets");
}

#[test]
fn a_formula_url_naming_an_unpublished_asset_fails_formula() {
    let release = Published::new();
    let formula = fs::read_to_string(release.release().join("winter.rb")).unwrap();
    release.asset(
        "winter.rb",
        &format!(
            "{formula}  url \"{}/winter-riscv.tar.xz\"\n  sha256 \"{}\"\n",
            release.base(),
            "0".repeat(64)
        ),
    );
    release
        .run()
        .verify_fails("formula", "is not a published asset");
}

#[test]
fn a_formula_checksum_that_is_not_the_published_one_fails_formula() {
    let release = Published::new();
    let formula = fs::read_to_string(release.release().join("winter.rb")).unwrap();
    release.asset(
        "winter.rb",
        &formula.replacen(&release.sha(ARCHIVES[0]), &"0".repeat(64), 1),
    );
    release.run().verify_fails("formula", "published checksum");
}

#[test]
fn the_verify_workflow_holds_read_access_and_no_secret() {
    let file = ".github/workflows/release-verify.yml";
    assert!(!root_file(file).contains("secrets."));
    let called = workflow(file);
    assert_eq!(called["permissions"]["contents"].as_str(), Some("read"));
    let plan = &called["on"]["workflow_call"]["inputs"]["plan"];
    assert_eq!(plan["required"].as_bool(), Some(true));
    assert_eq!(plan["type"].as_str(), Some("string"));
    let release = workflow(".github/workflows/release.yml");
    assert_eq!(
        permission(&release["jobs"]["custom-release-verify"], "contents").as_deref(),
        Some("read")
    );
}

#[test]
fn an_annotated_tag_is_peeled_to_the_commit_it_names() {
    let release = Published::new();
    release.mark("annotated", "tag", "");
    release.run().passes();
}

#[test]
fn an_attestation_built_by_another_workflow_fails_attestation() {
    let release = Published::new();
    release.mark("workflow", ARCHIVES[0], "other.yml");
    release.run().verify_fails(
        "attestation",
        &format!(
            "{} was not built by release.yml at {VERIFY_TAG}",
            ARCHIVES[0]
        ),
    );
}
