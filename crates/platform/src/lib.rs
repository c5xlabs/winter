//! Winter platform: command parsing, reply rendering, version resolution, cached-component
//! dispatch, process replacement and launch contracts for the `winter` executable.
//!
//! The platform has five effectful adapters: [`UnixProcess`] process replacement, the
//! [`HostFiles`] adapter, which reads configuration files, component manifests and legacy
//! sources, and three private legacy adapters: the venv adapter, which holds the lease and sync
//! stamp of the legacy CLI's environment, the uv synchronizer, and the bootstrap write of an
//! absent workspace configuration. [`HostLegacySetup`] composes the legacy ones. Everything else
//! performs no I/O. Callers pass argument vectors and an executable identity and receive
//! [`Request`] and [`Reply`] values. [`classify`] also routes component and legacy command lines
//! to a [`Route`].
//!
//! The [`Process`], [`ConfigFiles`] and [`LegacySetup`] ports, [`resolve`], [`prepare`],
//! [`run_dispatch`], [`dispatch_failure_reply`] and the dispatch and legacy launch contracts
//! exist in every configuration:
//!
//! ```
//! use winter_platform::{
//!     ConfigFiles, DispatchEnv, DispatchError, DispatchRequest, ExecRequest, HostFiles,
//!     HostLegacySetup, LegacyEnv, LegacyError, LegacyRequest, LegacySetup, Process, Role,
//!     Selection, SelectionSource, UnixProcess, Version, VersionError, dispatch_failure_reply,
//!     legacy_failure_reply, prepare, resolve, run_dispatch, run_legacy,
//! };
//! ```
#![cfg_attr(
    not(feature = "dev-sample"),
    doc = "\nProduction builds do not contain the sample handoff:\n\n```compile_fail\nuse winter_platform::run_sample;\n```"
)]

mod capture;
mod cli;
mod dispatch;
mod exec_image;
mod legacy;
mod process;
#[cfg(feature = "dev-sample")]
mod sample;
mod selection;

pub use capture::{CaptureError, XdgHomes, capture_failure_reply, xdg_homes};
#[cfg(feature = "dev-sample")]
pub use cli::launch_failure_reply;
pub use cli::{
    Classification, CliIdentity, Control, Reply, Request, Route, UsageError, classify,
    control_reply, dispatch_failure_reply, legacy_failure_reply, parse, usage_reply,
};
pub use dispatch::{
    DispatchEnv, DispatchError, DispatchRequest, Role, Selection, SelectionSource, prepare,
    resolve, run_dispatch,
};
pub use legacy::{HostLegacySetup, LegacyEnv, LegacyError, LegacyRequest, LegacySetup, run_legacy};
pub use process::{ExecRequest, Process, UnixProcess, terminate_by_signal};
#[cfg(feature = "dev-sample")]
pub use sample::{LaunchError, SAMPLE_PATH_ENV, SampleRequest, run_sample};
pub use selection::{ConfigFiles, HostFiles, Version, VersionError};
