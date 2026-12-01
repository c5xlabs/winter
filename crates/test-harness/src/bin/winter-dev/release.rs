//! The release workflow's generated files: `.github/workflows/release.yml` is written by the pinned
//! `cargo-dist` from `dist-workspace.toml`, and [`generate_check`] fails while the committed file differs.

use super::checked;
use super::tools::{self, Tool};
use std::path::Path;
use std::sync::atomic::AtomicBool;

const WORKFLOW: &str = ".github/workflows/release.yml";
const REGENERATE: &str = ".tools/bin/dist generate";

/// `dist generate --check`, offline, from the checkout root.
pub fn generate_check(root: &Path, cancel: &AtomicBool) -> Result<(), String> {
    let tool = tools::preflight(root, Tool::Dist, cancel)?;
    let mut cmd = tools::dist(root, &tool);
    cmd.args(["generate", "--check"]);
    checked(&mut cmd, cancel).map(|_| ()).map_err(|e| {
        format!(
            "{e}\n{WORKFLOW} is out of date with dist-workspace.toml; run {REGENERATE} and never edit it by hand"
        )
    })
}

#[cfg(test)]
mod tests;
