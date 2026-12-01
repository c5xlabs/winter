use super::super::check;
use super::*;
use crate::tests::scratch;
use std::collections::BTreeMap;
use std::path::PathBuf;

const ADDED: &str = "---\nkind: added\n---\n\n`winter sample` is new.\n";
const FIXED: &str = "---\nkind: fixed\n---\n\n`winter --help` lists every command.\n";
const BREAKING: &str = "---\nkind: changed\nbreaking: true\n---\n\n\
    `winter --version` prints the full version.\n\n## Upgrade\n\nAccept a prerelease suffix.\n";

// A repository holding the checkout's pinned tools and Markdown configuration.
struct Repo(tempfile::TempDir);
impl Repo {
    fn new() -> Self {
        let repo = Repo(scratch());
        let real = crate::root();
        for file in ["dev-tools.env", "dprint.json", ".rumdl.toml"] {
            fs::copy(real.join(file), repo.path(file)).unwrap();
        }
        std::os::unix::fs::symlink(real.join(".tools"), repo.path(".tools")).unwrap();
        repo.git(&["init", "--quiet", "--initial-branch=master"]);
        // `cut` runs git with the host's configuration; this decides how it abbreviates.
        repo.git(&["config", "core.abbrev", "7"]);
        repo
    }
    fn path(&self, path: &str) -> PathBuf {
        self.0.path().join(path)
    }
    fn write(&self, path: &str, text: &str) {
        fs::create_dir_all(self.path(path).parent().unwrap()).unwrap();
        fs::write(self.path(path), text).unwrap();
    }
    fn read(&self, path: &str) -> String {
        fs::read_to_string(self.path(path)).unwrap()
    }
    fn git(&self, args: &[&str]) -> String {
        let mut cmd = Command::new("git");
        for key in GIT_REDIRECTS.into_iter().chain(["GIT_INDEX_FILE"]) {
            cmd.env_remove(key);
        }
        let output = cmd
            .args(["-c", "user.name=t", "-c", "user.email=t@example.invalid"])
            .args(["-c", "commit.gpgsign=false", "-c", "tag.gpgsign=false"])
            .args(args)
            .current_dir(self.0.path())
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(output.status.success(), "git {args:?}: {output:?}");
        String::from_utf8(output.stdout).unwrap()
    }
    // A commit with the subject, returning how the commit list names it.
    fn commit(&self, subject: &str) -> String {
        self.git(&["commit", "--quiet", "--allow-empty", "-m", subject]);
        self.git(&["log", "-1", "--format=%h"]).trim().to_owned()
    }
    fn cut(&self, version: &str) -> Result<(), String> {
        cut(self.0.path(), version, &AtomicBool::new(false))
    }
    // The `dprint`, `rumdl` and notes gates over the tree.
    fn assert_gates_pass(&self) {
        let cancel = AtomicBool::new(false);
        crate::checks::dprint(self.0.path(), "check", &cancel).unwrap();
        let tool = tools::preflight(self.0.path(), Tool::Rumdl, &cancel).unwrap();
        let mut cmd = Command::new(tool);
        cmd.args(["check", "."]).current_dir(self.0.path());
        checked(&mut cmd, &cancel).unwrap();
        check(self.0.path()).unwrap();
    }
    // Every directory and file outside `.git`, a file with its content.
    fn snapshot(&self) -> BTreeMap<PathBuf, String> {
        let mut files = BTreeMap::new();
        let mut dirs = vec![self.0.path().to_owned()];
        while let Some(dir) = dirs.pop() {
            for entry in fs::read_dir(dir).unwrap() {
                let entry = entry.unwrap();
                let path = entry.path();
                if entry.file_name() == ".git" || entry.file_name() == ".tools" {
                    continue;
                }
                if entry.file_type().unwrap().is_dir() {
                    files.insert(path.clone(), String::new());
                    dirs.push(path);
                } else {
                    files.insert(path.clone(), fs::read_to_string(path).unwrap());
                }
            }
        }
        files
    }
}

#[test]
fn a_section_orders_upgrades_and_kinds_and_lists_commits_since_the_previous_stable_tag() {
    let repo = Repo::new();
    let released = repo.commit("feat: shipped before");
    repo.git(&["tag", "v0.0.9"]);
    // The stable tag sits on a release branch that `master` does not contain.
    repo.git(&["switch", "--quiet", "-c", "release/0.1.0"]);
    let promotion = repo.commit("chore(release): v0.1.0");
    repo.git(&["tag", "v0.1.0"]);
    repo.git(&["switch", "--quiet", "master"]);
    let first = repo.commit("feat: since the release");
    // Neither a candidate nor a later release bounds the list.
    repo.git(&["tag", "v0.2.0-rc.1"]);
    repo.git(&["tag", "v0.3.0"]);
    let second = repo.commit("fix: through head");
    repo.write("changes/unreleased/a-feature.md", ADDED);
    repo.write("changes/unreleased/b-fix.md", FIXED);
    repo.write("changes/unreleased/z-breaking.md", BREAKING);
    repo.write(
        "changes/unreleased/c-removed.md",
        "---\nkind: removed\n---\n\n`--old` is gone.\n\n## Upgrade\n\nUse `--new`.\n",
    );
    repo.cut("0.2.0").unwrap();

    assert_eq!(
        repo.read("CHANGELOG.md"),
        format!(
            "# Changelog\n\n## 0.2.0\n\n### Upgrade notes\n\nAccept a prerelease suffix.\n\n\
             <!-- -->\n\n\
             Use `--new`.\n\n### Added\n\n- `winter sample` is new.\n\n### Changed\n\n\
             - `winter --version` prints the full version.\n\n### Removed\n\n- `--old` is gone.\n\n\
             ### Fixed\n\n- `winter --help` lists every command.\n\n### Installing\n\n\
             See [Install](https://github.com/c5xlabs/winter#install), including the one step a \
             browser-downloaded macOS archive\nneeds before it runs.\n\n\
             <details><summary>Commits</summary>\n\n<!-- dprint-ignore -->\n\
             - `fix: through head` ({second})\n- `feat: since the release` ({first})\n\n\
             </details>\n"
        )
    );
    let changelog = repo.read("CHANGELOG.md");
    assert!(!changelog.contains(&promotion) && !changelog.contains(&released));
    assert!(!repo.path("changes/unreleased").exists());
    assert_eq!(repo.read("changes/0.2.0/a-feature.md"), ADDED);
    assert_eq!(repo.read("changes/0.2.0/z-breaking.md"), BREAKING);
    repo.assert_gates_pass();
}

#[test]
fn without_a_stable_tag_every_commit_is_listed_literally() {
    let repo = Repo::new();
    let subjects = [
        "initial",
        "docs: name the <details> and </details> elements",
        "`tick` leads",
        "fix: ends in ``two``",
        "feat: a subject long enough that wrapping it would start a line with markup, which is \
         what the one hundred and twenty column limit asks <div>an element</div> <!-- and more",
    ];
    let shas: Vec<_> = subjects.iter().map(|s| repo.commit(s)).collect();
    repo.git(&["tag", "v0.1.0-rc.1"]);
    repo.write("changes/unreleased/a-feature.md", ADDED);
    repo.cut("0.1.0").unwrap();

    let changelog = repo.read("CHANGELOG.md");
    let spans = [
        "`initial`".to_owned(),
        format!("`{}`", subjects[1]),
        "`` `tick` leads ``".to_owned(),
        "` fix: ends in ``two`` `".to_owned(),
        format!("`{}`", subjects[4]),
    ];
    for (span, sha) in spans.iter().zip(&shas) {
        assert!(
            changelog.contains(&format!("\n- {span} ({sha})\n")),
            "{span}\n{changelog}"
        );
    }
    repo.assert_gates_pass();
}

#[test]
fn a_second_cut_adds_the_new_note_and_keeps_every_other_section() {
    let repo = Repo::new();
    repo.commit("initial");
    let newer = "## 0.3.0\n\nHand  written,   kept as it is.\n\n";
    let older = "## 0.0.1\n\n* not reformatted\n";
    repo.write("CHANGELOG.md", &format!("# Changelog\n\n{newer}{older}"));
    repo.write("changes/unreleased/a-feature.md", ADDED);
    repo.cut("0.1.0").unwrap();
    let first = repo.read("CHANGELOG.md");
    assert!(first.starts_with(&format!("# Changelog\n\n{newer}## 0.1.0\n\n")));
    assert!(first.ends_with(&format!("</details>\n\n{older}")));

    repo.commit("fix: landed after the first candidate");
    repo.write("changes/unreleased/b-fix.md", FIXED);
    repo.cut("0.1.0").unwrap();
    let second = repo.read("CHANGELOG.md");
    assert!(second.starts_with(&format!("# Changelog\n\n{newer}## 0.1.0\n\n")));
    assert!(second.ends_with(&format!("</details>\n\n{older}")));
    assert!(second.contains("- `winter sample` is new."));
    assert!(second.contains("- `winter --help` lists every command."));
    assert!(second.contains("landed after the first candidate"));
    assert_eq!(second.matches("## 0.1.0").count(), 1);
    assert_eq!(repo.read("changes/0.1.0/a-feature.md"), ADDED);
    assert_eq!(repo.read("changes/0.1.0/b-fix.md"), FIXED);
    assert!(!repo.path("changes/unreleased").exists());

    repo.cut("0.1.0").unwrap();
    assert_eq!(repo.read("CHANGELOG.md"), second);
}

#[test]
fn a_cut_without_notes_says_so_and_creates_no_directory() {
    let repo = Repo::new();
    repo.commit("initial");
    repo.cut("0.1.0").unwrap();
    assert!(repo.read("CHANGELOG.md").contains(NO_CHANGE));
    assert!(!repo.path("changes").exists());
    repo.assert_gates_pass();
}

#[test]
fn multi_block_and_long_bodies_pass_the_gates() {
    let repo = Repo::new();
    repo.commit("initial");
    let long = "word ".repeat(23);
    repo.write(
        "changes/unreleased/long.md",
        &format!("---\nkind: added\n---\n\n{}\n", long.trim_end()),
    );
    repo.write(
        "changes/unreleased/blocks.md",
        "---\nkind: removed\n---\n\n`--old` is gone:\n\n- one\n- two\n\n## Upgrade\n\n\
         Run:\n\n```sh\nwinter --new\n```\n",
    );
    repo.cut("0.1.0").unwrap();
    assert!(
        repo.read("CHANGELOG.md")
            .contains("- `--old` is gone:\n\n  - one\n  - two\n")
    );
    repo.assert_gates_pass();
}

#[test]
fn lists_and_blocks_from_separate_notes_stay_apart() {
    for (first, second) in [
        ("1. Stop.\n2. Start.", "1. Edit.\n2. Save."),
        ("- Stop.", "- Edit."),
    ] {
        let repo = Repo::new();
        repo.commit("initial");
        for (id, upgrade) in [("a", first), ("b", second)] {
            repo.write(
                &format!("changes/unreleased/{id}.md"),
                &format!("---\nkind: removed\n---\n\n`{id}` is gone.\n\n## Upgrade\n\n{upgrade}\n"),
            );
        }
        for (id, body) in [
            ("c", "`c` reads:\n\n| a |\n| - |\n| 1 |"),
            ("d", "`d` is new."),
            ("e", "`e` runs:\n\n```sh\nwinter\n```"),
            ("f", "`f` is new."),
        ] {
            repo.write(
                &format!("changes/unreleased/{id}.md"),
                &format!("---\nkind: added\n---\n\n{body}\n"),
            );
        }
        repo.assert_gates_pass();
        repo.cut("0.1.0").unwrap();
        assert!(
            repo.read("CHANGELOG.md")
                .contains(&format!("{first}\n\n<!-- -->\n\n{second}\n"))
        );
        repo.assert_gates_pass();
    }
}

#[test]
fn a_refused_cut_writes_nothing() {
    let repo = Repo::new();
    repo.commit("initial");
    repo.write("changes/unreleased/a-feature.md", ADDED);
    let before = repo.snapshot();
    for version in [
        "0.1.0-rc.1",
        "v0.1.0",
        "0.1",
        "01.0.0",
        "0.1.0+1",
        "",
        "../x",
    ] {
        let e = repo.cut(version).unwrap_err();
        assert!(e.contains("is not a stable version"), "{version}: {e}");
    }
    assert_eq!(repo.snapshot(), before);

    repo.write("changes/unreleased/bad.md", "---\nkind: added\n---\n");
    let before = repo.snapshot();
    assert_eq!(
        repo.cut("0.1.0").unwrap_err(),
        "notes: changes/unreleased/bad.md: empty body"
    );
    assert_eq!(repo.snapshot(), before);

    // Another release without its section is a fault; only the one being cut is exempt.
    fs::remove_file(repo.path("changes/unreleased/bad.md")).unwrap();
    repo.write("changes/0.0.1/earlier.md", FIXED);
    let before = repo.snapshot();
    assert!(repo.cut("0.1.0").unwrap_err().contains("no `## 0.0.1`"));
    assert_eq!(repo.snapshot(), before);
}

#[test]
fn a_cut_makes_no_commit_and_no_tag() {
    let repo = Repo::new();
    let head = repo.commit("initial");
    repo.write("changes/unreleased/a-feature.md", ADDED);
    repo.cut("0.1.0").unwrap();
    assert_eq!(repo.git(&["log", "--format=%h"]).trim(), head);
    assert_eq!(repo.git(&["tag"]), "");
    assert_eq!(repo.git(&["diff", "--cached", "--name-only"]), "");
}

#[test]
fn notes_are_listed_by_id() {
    let repo = Repo::new();
    repo.commit("initial");
    repo.write("changes/unreleased/help-listing.md", FIXED);
    repo.write(
        "changes/unreleased/help.md",
        &FIXED.replace("every", "each"),
    );
    repo.cut("0.1.0").unwrap();
    assert!(repo.read("CHANGELOG.md").contains(
        "- `winter --help` lists each command.\n- `winter --help` lists every command.\n"
    ));
}

#[test]
fn releases_are_ordered_by_number() {
    assert!(release_key("0.10.0") > release_key("0.9.9"));
    assert!(release_key("10.0.0") > release_key("9.99.99"));
    assert_eq!(
        splice("## 0.9.0\n", "0.10.0", "## 0.10.0\n"),
        "## 0.10.0\n\n## 0.9.0\n"
    );
    assert_eq!(
        splice("# Changelog\n\n## 0.2.0\n", "0.1.1", "## 0.1.1\n"),
        "# Changelog\n\n## 0.2.0\n\n## 0.1.1\n"
    );
}
