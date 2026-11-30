//! Winter platform: command parsing, reply rendering, version resolution, cached-component
//! dispatch, process replacement and launch contracts for the `winter` executable.
//!
//! The platform has three effectful adapters: [`UnixProcess`] process replacement, the
//! [`HostFiles`] adapter, which reads configuration files, component manifests and legacy
//! sources, and the private legacy venv adapter, which holds the lease and sync stamp of the
//! legacy CLI's environment. Everything else performs no I/O. Callers pass argument vectors and
//! an executable identity and receive [`Request`] and [`Reply`] values. [`classify`] also routes
//! component and legacy command lines to a [`Route`].
//!
//! The [`Process`], [`ConfigFiles`] and [`LegacySetup`] ports, [`resolve`], [`prepare`],
//! [`run_dispatch`], [`dispatch_failure_reply`] and the dispatch and legacy launch contracts
//! exist in every configuration:
//!
//! ```
//! use winter_platform::{
//!     ConfigFiles, DispatchEnv, DispatchError, DispatchRequest, ExecRequest, HostFiles, LegacyEnv,
//!     LegacyError, LegacyRequest, LegacySetup, Process, Role, Selection, SelectionSource,
//!     UnixProcess, Version, VersionError, dispatch_failure_reply, prepare, resolve, run_dispatch,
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
mod selection;

#[cfg(feature = "dev-sample")]
pub use cli::launch_failure_reply;
pub use cli::{
    Classification, CliIdentity, Control, Reply, Request, Route, UsageError, classify,
    control_reply, dispatch_failure_reply, parse, usage_reply,
};
pub use dispatch::{
    DispatchEnv, DispatchError, DispatchRequest, Role, Selection, SelectionSource, prepare,
    resolve, run_dispatch,
};
pub use legacy::{LegacyEnv, LegacyError, LegacyRequest, LegacySetup};
pub use process::{ExecRequest, Process, UnixProcess};
#[cfg(feature = "dev-sample")]
pub use sample::{LaunchError, SAMPLE_PATH_ENV, SampleRequest, run_sample};
pub use selection::{ConfigFiles, HostFiles, Version, VersionError};
