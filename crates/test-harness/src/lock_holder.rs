//! A second process that holds an advisory lock, for the suites that contend for one.

use std::fs;
use std::os::fd::AsRawFd;
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{ReplyStream, Running, RuntimeFixture, start};

const HOLD_LOCK: &str = "WINTER_TEST_HOLD_LOCK";
const HOLD_GATE: &str = "WINTER_TEST_HOLD_GATE";
// The contention tests can perform several consecutive 20-second observations.
const HOLD_TIMEOUT: Duration = Duration::from_secs(120);

/// The cache sentinel for an existing configuration directory.
pub fn defaults_lock(config_dir: &Path, cache_home: &Path) -> std::path::PathBuf {
    let dir = fs::metadata(config_dir).unwrap();
    cache_home
        .join("winter")
        .join(format!("defaults-{}-{}.lock", dir.dev(), dir.ino()))
}

/// Starts [`lock_holder_child`] and returns once it holds `lock`, which it keeps until `gate`
/// exists.
pub fn hold_lock(runtime: &RuntimeFixture, lock: &Path, gate: &Path) -> Running {
    let mut call = runtime.invocation(std::env::current_exe().unwrap());
    call.args = [
        "--exact",
        "lock_holder::lock_holder_child",
        "--nocapture",
        "--test-threads=1",
    ]
    .map(Into::into)
    .to_vec();
    call.env.insert(HOLD_LOCK.into(), lock.into());
    call.env.insert(HOLD_GATE.into(), gate.into());
    // Include acquisition and cleanup time in addition to the child's hold deadline.
    call.timeout = Duration::from_secs(150);
    let mut holder = start(call).unwrap();
    holder
        .wait_for(ReplyStream::Stdout, b"holding the lock")
        .unwrap();
    holder
}

/// Runs only as the child of [`hold_lock`], which owns the lock it takes and the file that
/// releases it.
pub fn lock_holder_child() {
    let (Some(lock), Some(gate)) = (std::env::var_os(HOLD_LOCK), std::env::var_os(HOLD_GATE))
    else {
        return;
    };
    let file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(lock)
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        // SAFETY: flock takes no pointers, and `file` is open.
        if unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
            break;
        }
        assert_eq!(
            std::io::Error::last_os_error().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert!(
            Instant::now() < deadline,
            "timed out acquiring fixture lock"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    println!("holding the lock");
    wait_for_gate(Path::new(&gate), HOLD_TIMEOUT);
}

fn wait_for_gate(gate: &Path, timeout: Duration) {
    let deadline = Instant::now() + timeout;
    while !gate.exists() {
        assert!(
            Instant::now() < deadline,
            "timed out waiting for fixture lock release"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lock_holder_gate_release_and_timeout() {
        let tree = crate::tempdir().unwrap();
        let gate = tree.path().join("release");
        let failure = std::panic::catch_unwind(|| wait_for_gate(&gate, Duration::ZERO));
        assert!(failure.is_err(), "an unreleased gate must fail");
        fs::write(&gate, "").unwrap();
        wait_for_gate(&gate, Duration::from_secs(1));
    }
}
