//! Winter platform: command parsing, reply rendering, process replacement and launch contracts
//! for the `winter` executable.
//!
//! The platform performs no I/O except the [`UnixProcess`] replacement adapter.
//! Callers pass argument vectors and an executable identity and receive [`Request`] and
//! [`Reply`] values.
//!
//! The [`Process`] and [`LegacySetup`] ports and the dispatch and legacy launch contracts exist
//! in every configuration:
//!
//! ```
//! use winter_platform::{
//!     DispatchEnv, DispatchError, DispatchRequest, ExecRequest, LegacyEnv, LegacyError,
//!     LegacyRequest, LegacySetup, Process, Role, Selection, SelectionSource, UnixProcess, Version,
//! };
//! ```
#![cfg_attr(
    not(feature = "dev-sample"),
    doc = "\nProduction builds do not contain the sample handoff:\n\n```compile_fail\nuse winter_platform::run_sample;\n```"
)]

mod cli;
mod dispatch;
mod legacy;
mod process;
#[cfg(feature = "dev-sample")]
mod sample;

#[cfg(feature = "dev-sample")]
pub use cli::launch_failure_reply;
pub use cli::{
    CliIdentity, Control, Reply, Request, UsageError, control_reply, parse, usage_reply,
};
pub use dispatch::{
    DispatchEnv, DispatchError, DispatchRequest, Role, Selection, SelectionSource, Version,
};
pub use legacy::{LegacyEnv, LegacyError, LegacyRequest, LegacySetup};
pub use process::{ExecRequest, Process, UnixProcess};
#[cfg(feature = "dev-sample")]
pub use sample::{LaunchError, SAMPLE_PATH_ENV, SampleRequest, run_sample};
