//! Shell scripts that stand in for external programs.

use std::fs::{self, Permissions};
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::thread;
use std::time::{Duration, Instant};

/// How long another thread's child may keep a new script busy.
const BUSY_LIMIT: Duration = Duration::from_secs(10);

/// Writes an executable `/bin/sh` script running `body` at `path`, creating its directory,
/// and returns once it can be executed: another thread's fork can briefly hold the descriptor
/// that wrote it.
pub fn write_script(path: &Path, body: &str) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        path,
        format!("#!/bin/sh\n[ \"$1\" = --probe ] && exit 0\n{body}\n"),
    )?;
    fs::set_permissions(path, Permissions::from_mode(0o755))?;
    let deadline = Instant::now() + BUSY_LIMIT;
    loop {
        match Command::new(path).arg("--probe").status() {
            Ok(status) if status.success() => return Ok(()),
            Ok(status) => return Err(io::Error::other(format!("the probe failed: {status}"))),
            Err(error)
                if error.kind() == io::ErrorKind::ExecutableFileBusy
                    && Instant::now() < deadline =>
            {
                thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}
