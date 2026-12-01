//! `THIRD-PARTY-NOTICES.md`: the licenses of the crates compiled into the production `winter`.
//!
//! The pinned `cargo-about` reads package `winter`'s default-feature graph under the checkout's
//! `about.toml` and renders it through `about.hbs`, offline. [`write`] is the one writer of the
//! file; [`check`] renders outside the checkout and compares.

use super::tools::{self, Tool};
use super::{checked, scratch_dir};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

const FILE: &str = "THIRD-PARTY-NOTICES.md";
const MANIFEST: &str = "crates/cli/Cargo.toml";
const RERUN: &str = "run cargo dev notices";

fn render(root: &Path, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let tool = tools::preflight(root, Tool::CargoAbout, cancel)?;
    let scratch = scratch_dir("winter-notices-")
        .map_err(|e| format!("cannot create a scratch directory: {e}"))?;
    let out = scratch.path().join(FILE);
    let mut cmd = tools::cargo_about(root, &tool);
    // No `--workspace` and no feature flags: the graph is the production `winter` alone.
    cmd.args(["generate", "--frozen", "--fail"])
        .args(["--manifest-path", MANIFEST])
        .args(["--config", "about.toml"])
        .arg("--output-file")
        .arg(&out)
        .arg("about.hbs");
    checked(&mut cmd, cancel)?;
    fs::read(&out).map_err(|e| format!("cargo-about wrote no output: {e}"))
}

pub fn write(root: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let notices = render(root, cancel)?;
    fs::write(root.join(FILE), notices).map_err(|e| format!("cannot write {FILE}: {e}"))
}

pub fn check(root: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let expected = render(root, cancel)?;
    match fs::read(root.join(FILE)) {
        Ok(found) if found == expected => Ok(()),
        Ok(_) => Err(format!("{FILE} is out of date; {RERUN}")),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Err(format!("{FILE} is missing; {RERUN}")),
        Err(e) => Err(format!("cannot read {FILE}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::scratch;
    use crate::{Configuration, cargo_plain, metadata};
    use std::collections::BTreeSet;

    /// A workspace holding only package `winter` where the checkout keeps it, with the
    /// checkout's pins, notices configuration and `cargo-about`.
    fn fixture() -> tempfile::TempDir {
        let dir = scratch();
        let (real, p) = (crate::root(), dir.path());
        for f in ["dev-tools.env", "about.toml", "about.hbs"] {
            fs::copy(real.join(f), p.join(f)).unwrap();
        }
        fs::create_dir_all(p.join(".tools/bin")).unwrap();
        std::os::unix::fs::symlink(
            tools::tool_path(&real, Tool::CargoAbout),
            tools::tool_path(p, Tool::CargoAbout),
        )
        .unwrap();
        fs::write(
            p.join("Cargo.toml"),
            "[workspace]\nmembers = [\"crates/cli\"]\nexclude = [\"vendor\"]\nresolver = \"3\"\n",
        )
        .unwrap();
        fs::create_dir_all(p.join("crates/cli/src")).unwrap();
        fs::write(p.join("crates/cli/src/main.rs"), "fn main() {}\n").unwrap();
        depend(p, "");
        dir
    }

    /// Declares the fixture's dependencies and locks them offline.
    fn depend(root: &Path, dependencies: &str) {
        declare(root, "publish = false\n", dependencies);
    }

    fn declare(root: &Path, package: &str, dependencies: &str) {
        fs::write(
            root.join(MANIFEST),
            format!(
                "[package]\nname = \"winter\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 {package}\n[dependencies]\n{dependencies}"
            ),
        )
        .unwrap();
        let mut cmd = cargo_plain(root);
        cmd.args(["generate-lockfile", "--offline"]);
        checked(&mut cmd, &AtomicBool::new(false)).unwrap();
    }

    #[test]
    fn a_new_dependency_fails_the_check_until_the_notices_are_rewritten() {
        let dir = fixture();
        let (root, cancel) = (dir.path(), AtomicBool::new(false));
        let e = check(root, &cancel).unwrap_err();
        assert!(e.contains("is missing") && e.contains(RERUN), "{e}");
        assert!(!root.join(FILE).exists(), "the check wrote the tree");
        write(root, &cancel).unwrap();
        check(root, &cancel).unwrap();
        let before = fs::read(root.join(FILE)).unwrap();

        // A version the checkout already locks, so bootstrap has fetched it.
        depend(root, "strsim = \"=0.11.1\"\n");
        let e = check(root, &cancel).unwrap_err();
        assert!(
            e.contains(FILE) && e.contains("out of date") && e.contains(RERUN),
            "{e}"
        );
        assert_eq!(fs::read(root.join(FILE)).unwrap(), before);

        write(root, &cancel).unwrap();
        check(root, &cancel).unwrap();
        let after = fs::read_to_string(root.join(FILE)).unwrap();
        assert!(after.contains("- strsim 0.11.1\n"), "{after}");
    }

    /// Writes a third-party crate under `vendor/` and returns its dependency line.
    fn vendor(root: &Path, name: &str, license: &str, text: Option<&str>) -> String {
        let dir = root.join("vendor").join(name);
        fs::create_dir_all(dir.join("src")).unwrap();
        fs::write(dir.join("src/lib.rs"), "").unwrap();
        fs::write(
            dir.join("Cargo.toml"),
            format!(
                "[package]\nname = \"{name}\"\nversion = \"1.0.0\"\nedition = \"2024\"\n\
                 license = \"{license}\"\n"
            ),
        )
        .unwrap();
        if let Some(text) = text {
            fs::write(dir.join("LICENSE"), text).unwrap();
        }
        format!("{name} = {{ path = \"../../vendor/{name}\" }}\n")
    }

    const MIT: &str = r#"Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"#;

    #[test]
    fn each_distinct_license_text_has_its_own_unescaped_section() {
        let dir = fixture();
        let (root, cancel) = (dir.path(), AtomicBool::new(false));
        let holders = [
            (
                "alpha",
                "Copyright (c) 2001 A <a@example.com> & `friends` = 'one'",
            ),
            (
                "beta",
                "Copyright (c) 2002 B <b@example.com> & \"others\" = 'two'",
            ),
        ];
        let mut dependencies = String::new();
        for (name, holder) in holders {
            let text = format!("{holder}\n\n{MIT}");
            dependencies += &vendor(root, name, "MIT", Some(&text));
        }
        depend(root, &dependencies);
        write(root, &cancel).unwrap();
        let notices = fs::read_to_string(root.join(FILE)).unwrap();
        let sections: Vec<_> = notices.split("\n## ").skip(1).collect();
        assert_eq!(sections.len(), holders.len(), "{notices}");
        for (name, holder) in holders {
            let section = sections
                .iter()
                .find(|s| s.contains(&format!("- {name} 1.0.0\n")))
                .unwrap_or_else(|| panic!("{name} is not listed: {notices}"));
            let text = format!("````text\n{holder}\n\n{MIT}");
            assert!(section.contains(&text), "{section}");
        }
    }

    #[test]
    fn an_unaccepted_license_fails_both_operations_and_writes_nothing() {
        let dir = fixture();
        let (root, cancel) = (dir.path(), AtomicBool::new(false));
        let refused = || {
            for result in [write(root, &cancel), check(root, &cancel)] {
                let e = result.unwrap_err();
                assert!(e.contains("failed to satisfy license requirements"), "{e}");
            }
            assert!(!root.join(FILE).exists());
        };
        // Permissive, but a license family the production graph does not need.
        depend(root, &vendor(root, "apache", "Apache-2.0", None));
        refused();
        // A workspace crate that is publishable is no longer ignored as private.
        declare(root, "license = \"FSL-1.1-ALv2\"\n", "");
        refused();
    }

    #[test]
    fn every_workspace_package_is_licensed_and_unpublishable() {
        let cancel = AtomicBool::new(false);
        let meta = metadata(&crate::root(), Configuration::Production, &cancel).unwrap();
        let packages = meta["packages"].as_array().unwrap();
        assert!(!packages.is_empty());
        for p in packages {
            assert_eq!(p["license"], "FSL-1.1-ALv2", "{}", p["name"]);
            assert_eq!(p["publish"], serde_json::json!([]), "{}", p["name"]);
        }
    }

    /// `name version` of what Cargo itself links into `winter` on the release targets.
    fn production_crates(root: &Path) -> BTreeSet<String> {
        let cancel = AtomicBool::new(false);
        let meta = metadata(root, Configuration::Production, &cancel).unwrap();
        let members: Vec<_> = meta["packages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["name"].as_str().unwrap())
            .collect();
        let mut crates = BTreeSet::new();
        for target in [
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-musl",
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
        ] {
            let mut cmd = cargo_plain(root);
            cmd.args(["tree", "--locked", "--offline", "--package", "winter"])
                .args(["--edges", "normal", "--target", target])
                .args(["--prefix", "none", "--format", "{p}"]);
            let out = checked(&mut cmd, &cancel).unwrap();
            for line in String::from_utf8(out.stdout).unwrap().lines() {
                let mut words = line.split_whitespace();
                if let (Some(name), Some(version)) = (words.next(), words.next())
                    && !members.contains(&name)
                {
                    crates.insert(format!("{name} {}", version.trim_start_matches('v')));
                }
            }
        }
        crates
    }

    #[test]
    fn the_committed_notices_list_exactly_the_third_party_production_crates() {
        let root = crate::root();
        let notices = fs::read_to_string(root.join(FILE)).unwrap();
        // Crate entries are the list lines above each license text.
        let listed: BTreeSet<_> = notices
            .split("\n## ")
            .skip(1)
            .flat_map(|section| section.split("````text").next().unwrap_or("").lines())
            .filter_map(|l| l.strip_prefix("- ").map(str::to_owned))
            .collect();
        assert!(listed.iter().any(|c| c.starts_with("clap ")), "{listed:?}");
        assert_eq!(listed, production_crates(&root));
    }
}
