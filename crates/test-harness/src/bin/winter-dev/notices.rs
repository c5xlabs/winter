//! `THIRD-PARTY-NOTICES.md`: the licenses of the crates compiled into the production `winter`.
//!
//! The pinned `cargo-about` reads package `winter`'s default-feature graph under the checkout's
//! `about.toml` and renders it through `about.hbs`, offline. [`write`] is the one writer of the
//! file; [`check`] renders outside the checkout and compares.

use super::checked;
use super::tools::{self, Tool};
use std::fs;
use std::io;
use std::path::Path;
use std::sync::atomic::AtomicBool;

const FILE: &str = "THIRD-PARTY-NOTICES.md";
const MANIFEST: &str = "crates/cli/Cargo.toml";
const RERUN: &str = "run cargo dev notices";

fn render(root: &Path, cancel: &AtomicBool) -> Result<Vec<u8>, String> {
    let tool = tools::preflight(root, Tool::CargoAbout, cancel)?;
    let scratch = match std::env::var_os("BLIZZARD_TMPDIR") {
        Some(p) => tempfile::tempdir_in(p),
        None => tempfile::tempdir(),
    }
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
            "[workspace]\nmembers = [\"crates/cli\"]\nresolver = \"3\"\n",
        )
        .unwrap();
        fs::create_dir_all(p.join("crates/cli/src")).unwrap();
        fs::write(p.join("crates/cli/src/main.rs"), "fn main() {}\n").unwrap();
        depend(p, "");
        dir
    }

    /// Declares the fixture's dependencies and locks them offline.
    fn depend(root: &Path, dependencies: &str) {
        fs::write(
            root.join(MANIFEST),
            format!(
                "[package]\nname = \"winter\"\nversion = \"0.1.0\"\nedition = \"2024\"\n\
                 publish = false\n\n[dependencies]\n{dependencies}"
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

    #[test]
    fn the_committed_notices_list_only_third_party_production_crates() {
        let root = crate::root();
        let notices = fs::read_to_string(root.join(FILE)).unwrap();
        // Crate entries are the list lines above each license text.
        let listed: Vec<_> = notices
            .split("\n## ")
            .skip(1)
            .flat_map(|section| section.split("````text").next().unwrap_or("").lines())
            .filter_map(|l| l.strip_prefix("- ")?.split(' ').next())
            .collect();
        assert!(listed.contains(&"clap"), "{listed:?}");
        let meta = metadata(&root, Configuration::Production, &AtomicBool::new(false)).unwrap();
        let members = meta["packages"].as_array().unwrap();
        let excluded = members.iter().map(|p| p["name"].as_str().unwrap()).chain([
            "serde_json",
            "pulldown-cmark",
            "cargo_metadata",
            "tempfile",
            "signal-hook",
        ]);
        for name in excluded {
            assert!(!listed.contains(&name), "{name} is listed");
        }
    }
}
