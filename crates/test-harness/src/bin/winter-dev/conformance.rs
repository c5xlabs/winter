//! The command-line style check: `scripts/cli-conformance.py` run on the built production
//! launcher, with nothing skipped. The launcher's tools are other executables, so the check lists
//! them without descending into them.
//!
//! Where an unprivileged network namespace is available (`unshare --user --map-root-user --net`),
//! the check runs inside one, which has no interface but a down loopback: a run that passes there
//! needed no network. Elsewhere it runs with only the check's own isolation, its service addresses
//! on a closed loopback port.

use super::{Configuration, build, checked};
use std::path::Path;
use std::process::Command;
use std::sync::atomic::AtomicBool;

pub const SCRIPT: &str = "scripts/cli-conformance.py";
/// The tools listed in root help, each another executable.
const TOOLS: [&str; 3] = ["workspace", "hub", "runner"];
const NAMESPACE: [&str; 4] = ["unshare", "--user", "--map-root-user", "--net"];

/// `python3`, after a check that it is Python 3.11 or newer.
pub fn python(cancel: &AtomicBool) -> Result<Command, String> {
    let mut probe = Command::new("python3");
    probe.args(["-c", "import sys; sys.exit(sys.version_info < (3, 11))"]);
    checked(&mut probe, cancel).map_err(|e| {
        format!("{e}\nthe CLI style check needs python3, version 3.11 or newer, on PATH")
    })?;
    Ok(Command::new("python3"))
}

/// Whether this host lets an unprivileged process enter a new network namespace.
fn namespace_available(cancel: &AtomicBool) -> bool {
    let mut probe = Command::new(NAMESPACE[0]);
    probe.args(&NAMESPACE[1..]).arg("true");
    checked(&mut probe, cancel).is_ok()
}

/// The arguments of the check on `cli`: every assertion, the tools not descended into.
pub fn arguments(root: &Path, cli: &Path) -> Vec<std::ffi::OsString> {
    let mut args = vec![root.join(SCRIPT).into_os_string()];
    for tool in TOOLS {
        args.push("--no-descend".into());
        args.push(tool.into());
    }
    args.push("--".into());
    args.push(cli.as_os_str().to_owned());
    args
}

pub fn check(root: &Path, cancel: &AtomicBool) -> Result<(), String> {
    python(cancel)?;
    let cli = build(root, Configuration::Production, cancel)?.cli;
    let mut cmd = if namespace_available(cancel) {
        eprintln!("winter-dev: running the CLI style check in a network namespace with no network");
        let mut cmd = Command::new(NAMESPACE[0]);
        cmd.args(&NAMESPACE[1..]).arg("python3");
        cmd
    } else {
        eprintln!(
            "winter-dev: no network namespace on this host; the CLI style check relies on its own isolation"
        );
        Command::new("python3")
    };
    cmd.args(arguments(root, &cli)).current_dir(root);
    let output = checked(&mut cmd, cancel)?;
    print!("{}", String::from_utf8_lossy(&output.stdout));
    Ok(())
}

#[cfg(test)]
mod tests;
