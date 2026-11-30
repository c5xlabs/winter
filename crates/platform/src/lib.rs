//! Winter platform: command parsing, reply rendering, version resolution, process replacement
//! and launch contracts for the `winter` executable.
//!
//! The platform's host I/O is the [`UnixProcess`] replacement adapter, the [`HostFiles`]
//! configuration reader and a private read-only filesystem adapter that nothing public reaches.
//! Callers pass argument vectors and an executable identity and receive [`Request`] and
//! [`Reply`] values. [`classify`] also routes component and legacy command lines to a
//! [`Route`].
//!
//! The [`Process`], [`ConfigFiles`] and [`LegacySetup`] ports, [`resolve`] and the dispatch and
//! legacy launch contracts exist in every configuration:
//!
//! ```
//! use winter_platform::{
//!     ConfigFiles, DispatchEnv, DispatchError, DispatchRequest, ExecRequest, HostFiles, LegacyEnv,
//!     LegacyError, LegacyRequest, LegacySetup, Process, Role, Selection, SelectionSource,
//!     UnixProcess, Version, VersionError, resolve,
//! };
//! ```
#![cfg_attr(
    not(feature = "dev-sample"),
    doc = "\nProduction builds do not contain the sample handoff:\n\n```compile_fail\nuse winter_platform::run_sample;\n```"
)]

mod cli;
mod dispatch;
mod fs;
mod legacy;
mod process;
#[cfg(feature = "dev-sample")]
mod sample;
mod selection;

#[cfg(feature = "dev-sample")]
pub use cli::launch_failure_reply;
pub use cli::{
    Classification, CliIdentity, Control, Reply, Request, Route, UsageError, classify,
    control_reply, parse, usage_reply,
};
pub use dispatch::{
    DispatchEnv, DispatchError, DispatchRequest, Role, Selection, SelectionSource, resolve,
};
pub use legacy::{LegacyEnv, LegacyError, LegacyRequest, LegacySetup};
pub use process::{ExecRequest, Process, UnixProcess};
#[cfg(feature = "dev-sample")]
pub use sample::{LaunchError, SAMPLE_PATH_ENV, SampleRequest, run_sample};
pub use selection::{ConfigFiles, HostFiles, Version, VersionError};
