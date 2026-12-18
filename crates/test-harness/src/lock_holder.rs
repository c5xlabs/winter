//! A second process that holds an advisory lock, for the suites that contend for one.

use std::fs;
use std::os::fd::AsRawFd;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::{ReplyStream, Running, RuntimeFixture, start};

const HOLD_LOCK: &str = "WINTER_TEST_HOLD_LOCK";
const HOLD_GATE: &str = "WINTER_TEST_HOLD_GATE";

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
    call.timeout = Duration::from_secs(30);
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
    // Ends by its own deadline when nobody releases it.
    let deadline = Instant::now() + Duration::from_secs(15);
    while !Path::new(&gate).exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
    }
}
