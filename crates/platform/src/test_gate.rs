//! Keeps tests that start processes apart from tests that take a lock in this process: venv leases
//! and version-cache locks.
//!
//! A child holds a copy of every lease descriptor until its `execve` has closed them, so a
//! lease one test thread has dropped can still look held while another thread is spawning.
//! A test that starts a process holds [`spawning`] for its whole body, and a test that takes
//! locks in this process holds [`leasing`]. A test that does both holds only [`spawning`],
//! which excludes every other holder.

use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

static GATE: RwLock<()> = RwLock::new(());

pub(crate) fn leasing() -> RwLockReadGuard<'static, ()> {
    GATE.read().unwrap_or_else(PoisonError::into_inner)
}

pub(crate) fn spawning() -> RwLockWriteGuard<'static, ()> {
    GATE.write().unwrap_or_else(PoisonError::into_inner)
}
