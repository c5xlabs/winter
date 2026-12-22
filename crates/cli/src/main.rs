//! The `winter` executable: composition root and sole owner of the process streams.
//!
//! [`run`] classifies the command line, captures the host inputs of the selected route only and
//! hands them to the platform. Dispatch and install derive their release access from the
//! leading `--offline` and the snapshot first; an offline route never constructs a release
//! client. `main` alone reads `std::env`, takes the wall-clock launch
//! instant and wires the host adapters.

use std::convert::Infallible;
use std::ffi::OsString;
use std::io::{self, Write};
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::process::ExitStatusExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use winter_platform::{
    Access, CacheView, CaptureError, Choice, CliIdentity, ConfigFiles, DispatchEnv,
    DispatchRequest, Dispatched, ExecRequest, GitHubReleases, HostFiles, HostLegacySetup,
    HostUserDefaults, HostVersionCache, InstallRequest, InstallScope, InstallTarget, Launch,
    LegacyEnv, LegacyError, LegacyRequest, LegacySetup, Limits, Management, OfflineSource,
    Prepared, Process, ReleaseAccess, ReleaseCatalog, ReleaseFork, ReleaseSource, Reply, Request,
    Resolution, Retirement, Route, RunRequest, UnixProcess, UserDefaults, VersionCache, Wanted,
    available_reply, capture_failure_reply, classify, control_reply, current, current_reply,
    dispatch_failure_reply, fetch_warning_notice, group_failure_reply,
    install_capture_failure_reply, install_reply, install_resolved, invalid_offline_reply,
    invalid_release_repo_reply, inventory_reply, launch_notice, legacy_failure_reply,
    list_available, list_local, manage_capture_failure_reply, manage_failure_reply,
    note_closed_standard_streams, prepare_launch, prepare_run, rehearsal_reply, release_access,
    replace_selected, run_install, run_legacy, standard_stream_was_closed, terminate_by_signal,
    uninstall, uninstall_reply, update_defaults, update_reply, usage_reply, use_default, use_reply,
    which, which_reply, xdg_homes,
};
#[cfg(feature = "dev-sample")]
use winter_platform::{launch_failure_reply, run_sample};

/// The target this launcher was built for, exported by the build script.
const TARGET: &str = env!("WINTER_TARGET");

/// Runs at load, before the Rust runtime reopens a closed standard stream.
// SAFETY: both sections hold C function pointers the loader calls before `main`, and this one
// only queries descriptor flags and sets an atomic.
#[used]
#[cfg_attr(target_os = "linux", unsafe(link_section = ".init_array"))]
#[cfg_attr(
    target_vendor = "apple",
    unsafe(link_section = "__DATA,__mod_init_func")
)]
static NOTE_CLOSED_STREAMS: extern "C" fn() = note_closed_standard_streams;

/// A standard stream as inherited: one closed at entry rejects every write.
struct Inherited(Option<std::fs::File>);

impl Inherited {
    /// Takes descriptor `fd`, 1 or 2, directly: std's stdout and stderr wrappers suppress
    /// `EBADF`, but write failures are part of the executable contract.
    fn stream(fd: RawFd) -> Self {
        // SAFETY: nothing else owns a standard descriptor, and the value lives until `main`
        // returns, so it is not closed before a replacement.
        Self((!standard_stream_was_closed(fd)).then(|| unsafe { std::fs::File::from_raw_fd(fd) }))
    }
}

impl Write for Inherited {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match &mut self.0 {
            Some(file) => file.write(bytes),
            None => Err(io::Error::other("the stream is closed")),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        self.0.as_mut().map_or(Ok(()), Write::flush)
    }
}

fn main() -> ExitCode {
    // Read first: the launch instant is that of the launcher's entry.
    let launched = SystemTime::now();
    let identity = CliIdentity {
        version: env!("CARGO_PKG_VERSION"),
    };
    let mut stdout = Inherited::stream(1);
    let mut stderr = Inherited::stream(2);
    let mut cwd = std::env::current_dir;
    let mut environment = || std::env::vars_os().collect();
    let mut releases = |inherited: &[(OsString, OsString)], fork: Option<&ReleaseFork>| {
        let source = GitHubReleases::from_environment(inherited, identity.version, Limits::DEFAULT);
        let source = match fork {
            Some(fork) => source.with_release_fork(fork),
            None => source,
        };
        Box::new(source) as Box<dyn ReleaseClient>
    };
    let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
    let defaults = HostUserDefaults::new(Limits::DEFAULT);
    let host = Host {
        cwd: &mut cwd,
        environment: &mut environment,
        files: &HostFiles,
        legacy: &mut HostLegacySetup,
        process: &mut UnixProcess,
        diagnostics: &mut stderr,
        releases: &mut releases,
        cache: &cache,
        view: &cache,
        retirement: &cache,
        defaults: &defaults,
    };
    let outcome = run(std::env::args_os().collect(), launched, identity, host);
    let code = write_reply(&outcome.reply, &mut stdout, &mut stderr);
    // A reply that could not be written exits 1 instead of repeating the signal.
    if let Some(signal) = outcome.signal
        && code == outcome.reply.exit_code
    {
        terminate_by_signal(signal);
    }
    ExitCode::from(code)
}

/// The host effects a route may use. Foundation controls and usage errors use none of them.
struct Host<'a> {
    cwd: &'a mut dyn FnMut() -> io::Result<PathBuf>,
    /// One snapshot of the inherited environment.
    environment: &'a mut dyn FnMut() -> Vec<(OsString, OsString)>,
    files: &'a dyn ConfigFiles,
    legacy: &'a mut dyn LegacySetup,
    process: &'a mut dyn Process,
    /// Receives the launcher's verbose line.
    diagnostics: &'a mut dyn Write,
    /// Builds the one live release client of an online route that needs it, from its snapshot
    /// and rehearsal fork: the exact source and release catalog of an install, a one-off run, a
    /// component invocation or a default change to a version, or the catalog of an available
    /// listing. An offline route, and every route that reads only local state, never calls it.
    releases: &'a mut ReleaseSources<'a>,
    cache: &'a dyn VersionCache,
    /// The read side of the same cache, which dispatch holds its entry through.
    view: &'a dyn CacheView,
    retirement: &'a dyn Retirement,
    /// The user's configuration, which `use`, `update` and a first ordinary invocation write.
    defaults: &'a dyn UserDefaults,
}

type ReleaseSources<'a> =
    dyn FnMut(&[(OsString, OsString)], Option<&ReleaseFork>) -> Box<dyn ReleaseClient> + 'a;

/// One lazily built release client, which binds the exact source and the release catalog.
trait ReleaseClient: ReleaseSource + ReleaseCatalog {}

impl<T: ReleaseSource + ReleaseCatalog> ReleaseClient for T {}

/// How the launcher ends when it was not replaced.
struct Outcome {
    reply: Reply,
    /// The signal to end by once the reply is written.
    signal: Option<i32>,
}

impl From<Reply> for Outcome {
    fn from(reply: Reply) -> Self {
        Self {
            reply,
            signal: None,
        }
    }
}

/// Routes `argv`. A successful dispatch replaces the process and does not return.
fn run(argv: Vec<OsString>, launched: SystemTime, identity: CliIdentity, host: Host) -> Outcome {
    let classification = match classify(argv, &identity) {
        Ok(classification) => classification,
        Err(error) => return usage_reply(error).into(),
    };
    let verbose = classification.verbose;
    let offline = classification.offline;
    match classification.route {
        Route::Foundation(Request::Control(control)) => control_reply(control, identity).into(),
        Route::Foundation(Request::Install(target)) => install(target, offline, host),
        Route::Foundation(Request::Manage(request)) => manage(request, offline, host),
        Route::Foundation(Request::Run(request)) => one_off(request, verbose, offline, host),
        #[cfg(feature = "dev-sample")]
        Route::Foundation(Request::Sample(request)) => {
            match run_sample(request, (host.environment)(), host.process) {
                Ok(never) => match never {},
                Err(error) => launch_failure_reply(error).into(),
            }
        }
        Route::Modern(request) => modern(request, verbose, offline, host),
        Route::Legacy(request) => legacy(request, verbose, launched, host),
    }
}

/// Dispatches a component group to its selected release, fetching that exact release first when
/// it is absent and release access is allowed. Online, a role with no selection launches its
/// latest stable release once it is saved as the user default through `Host.defaults`, the
/// route's only write besides the version cache. Fetch warnings and the saved default are
/// written to stderr before the replacement; a notice that cannot be written stops it.
fn modern(request: DispatchRequest, verbose: bool, offline: bool, host: Host) -> Outcome {
    let role = request.role;
    let refused = |error| Outcome::from(capture_failure_reply(Some(role), error));
    let inherited = (host.environment)();
    let access = match release_access(offline, &inherited) {
        Ok(access) => access,
        Err(error) => return invalid_offline_reply(error).into(),
    };
    let cwd = match (host.cwd)() {
        Ok(cwd) => cwd,
        Err(error) => return refused(CaptureError::WorkingDirectory(error)),
    };
    let homes = match xdg_homes(&inherited) {
        Ok(homes) => homes,
        Err(error) => return refused(error),
    };
    let env = DispatchEnv {
        cwd,
        config_home: homes.config_home,
        cache_home: homes.cache_home,
        target: TARGET,
        inherited,
    };
    let client = match access {
        ReleaseAccess::Online => Some((host.releases)(&env.inherited, None)),
        ReleaseAccess::Offline => None,
    };
    let release = match client.as_deref() {
        Some(client) => Access::Online {
            catalog: client,
            source: client,
        },
        None => Access::Offline,
    };
    let Dispatched {
        prepared,
        warnings,
        saved,
    } = prepare_launch(
        request,
        &env,
        host.files,
        host.defaults,
        host.view,
        host.cache,
        release,
    );
    let notice = launch_notice(&warnings, saved.as_ref());
    let Prepared {
        request,
        selection,
        entry,
    } = match prepared {
        Ok(prepared) => prepared,
        Err(failure) => {
            let mut reply = group_failure_reply(
                failure,
                &env.inherited,
                access,
                TARGET,
                Limits::DEFAULT.lock_wait,
            );
            let mut stderr = notice;
            stderr.append(&mut reply.stderr);
            reply.stderr = stderr;
            return reply.into();
        }
    };
    if !notice.is_empty()
        && host
            .diagnostics
            .write_all(&notice)
            .and_then(|()| host.diagnostics.flush())
            .is_err()
    {
        return unwritten().into();
    }
    let mut process = Announcing::new(verbose, host.process, host.diagnostics);
    // `entry` is held across the replacement, which releases it by closing its descriptor.
    let error = replace_selected(request, selection, &mut process);
    drop(entry);
    if process.failed {
        return unwritten().into();
    }
    Outcome::from(dispatch_failure_reply(error, &env.inherited, access))
}

/// Runs an exact release named on the command line, fetching it into the version cache first
/// when it is absent and release access is allowed. Reads no selection, catalog or rehearsal
/// variable, and saves nothing; the handoff is that of [`modern`].
fn one_off(request: RunRequest, verbose: bool, offline: bool, host: Host) -> Outcome {
    let role = request.role;
    let refused = |error| Outcome::from(capture_failure_reply(Some(role), error));
    let inherited = (host.environment)();
    let access = match release_access(offline, &inherited) {
        Ok(access) => access,
        Err(error) => return invalid_offline_reply(error).into(),
    };
    let cwd = match (host.cwd)() {
        Ok(cwd) => cwd,
        Err(error) => return refused(CaptureError::WorkingDirectory(error)),
    };
    let homes = match xdg_homes(&inherited) {
        Ok(homes) => homes,
        Err(error) => return refused(error),
    };
    let env = DispatchEnv {
        cwd,
        config_home: homes.config_home,
        cache_home: homes.cache_home,
        target: TARGET,
        inherited,
    };
    let source = match access {
        ReleaseAccess::Online => Some((host.releases)(&env.inherited, None)),
        ReleaseAccess::Offline => None,
    };
    let source = source.as_deref().map(|client| client as &dyn ReleaseSource);
    let Launch { prepared, warning } = prepare_run(request, &env, host.view, host.cache, source);
    let notice = warning
        .as_ref()
        .map(fetch_warning_notice)
        .unwrap_or_default();
    let failure = |error| {
        let mut reply = dispatch_failure_reply(error, &env.inherited, access);
        let mut stderr = notice.clone();
        stderr.append(&mut reply.stderr);
        reply.stderr = stderr;
        Outcome::from(reply)
    };
    let Prepared {
        request,
        selection,
        entry,
    } = match prepared {
        Ok(prepared) => prepared,
        Err(error) => return failure(error),
    };
    if !notice.is_empty()
        && host
            .diagnostics
            .write_all(&notice)
            .and_then(|()| host.diagnostics.flush())
            .is_err()
    {
        return unwritten().into();
    }
    let mut process = Announcing::new(verbose, host.process, host.diagnostics);
    // `entry` is held across the replacement, which releases it by closing its descriptor.
    let error = replace_selected(request, selection, &mut process);
    drop(entry);
    if process.failed {
        return unwritten().into();
    }
    Outcome::from(dispatch_failure_reply(error, &env.inherited, access))
}

/// Answers a management command. It captures the snapshot, the working directory and the XDG
/// directories once and never replaces the process. `which`, `list` and `current` read selections through
/// `Host.files` and the cache through `Host.view` only, and install and write nothing; an
/// online available listing builds a release client for its catalog alone and reads no
/// selection. `use` and `update` alone write, and only the user default through
/// `Host.defaults`. An online `use` set and an online `update` build one client without a fork,
/// and a clear builds none.
fn manage(request: Management, offline: bool, host: Host) -> Outcome {
    let refused = |error| Outcome::from(manage_capture_failure_reply(&request, error));
    let inherited = (host.environment)();
    let access = match release_access(offline, &inherited) {
        Ok(access) => access,
        Err(error) => return invalid_offline_reply(error).into(),
    };
    let cwd = match (host.cwd)() {
        Ok(cwd) => cwd,
        Err(error) => return refused(CaptureError::WorkingDirectory(error)),
    };
    let homes = match xdg_homes(&inherited) {
        Ok(homes) => homes,
        Err(error) => return refused(error),
    };
    let env = DispatchEnv {
        cwd,
        config_home: homes.config_home,
        cache_home: homes.cache_home,
        target: TARGET,
        inherited,
    };
    match &request {
        Management::Which(role) => match which(*role, &env, host.files, host.view) {
            Ok(executable) => which_reply(&executable),
            Err(error) => manage_failure_reply(&request, error, &env.inherited, access),
        },
        Management::List {
            role: Some(role),
            available: true,
        } => {
            let client = match access {
                ReleaseAccess::Online => Some((host.releases)(&env.inherited, None)),
                ReleaseAccess::Offline => None,
            };
            let catalog = client
                .as_deref()
                .map(|client| client as &dyn ReleaseCatalog);
            let result = list_available(*role, TARGET, &env.cache_home, catalog, host.view);
            available_reply(*role, &result)
        }
        Management::List { role, .. } => {
            inventory_reply(&list_local(*role, &env, host.files, host.view))
        }
        Management::Current => current_reply(&current(&env, host.files, host.view)),
        Management::Use { role, choice } => {
            let client = match (access, choice) {
                (ReleaseAccess::Online, Choice::Set(_)) => {
                    Some((host.releases)(&env.inherited, None))
                }
                _ => None,
            };
            let release = match client.as_deref() {
                Some(client) => Access::Online {
                    catalog: client,
                    source: client,
                },
                None => Access::Offline,
            };
            let report = use_default(
                *role,
                choice,
                &env,
                host.files,
                host.defaults,
                host.view,
                host.cache,
                release,
            );
            use_reply(&report, &env.inherited, access, Limits::DEFAULT.lock_wait)
        }
        Management::Update { role, check } => {
            let client = match access {
                ReleaseAccess::Online => Some((host.releases)(&env.inherited, None)),
                ReleaseAccess::Offline => None,
            };
            let release = match client.as_deref() {
                Some(client) => Access::Online {
                    catalog: client,
                    source: client,
                },
                None => Access::Offline,
            };
            let report = update_defaults(
                *role,
                *check,
                &env,
                host.files,
                host.defaults,
                host.view,
                host.cache,
                release,
            );
            update_reply(&report, &env.inherited, access, Limits::DEFAULT.lock_wait)
        }
        Management::Uninstall(role, version) => {
            let report = uninstall(
                *role,
                version,
                &env,
                host.files,
                host.defaults,
                host.retirement,
            );
            uninstall_reply(&report, Limits::DEFAULT.lock_wait)
        }
    }
    .into()
}

/// Installs component releases into the version cache, or into a fork's own cache when the
/// named exact release is rehearsed. Every other form reads the working directory, and reads
/// selections; online, the latest release is discovered through the same client that fetches it.
/// Offline, the same cache home is searched, every absent release is refused by
/// [`OfflineSource`] and nothing is discovered.
fn install(target: InstallTarget, offline: bool, host: Host) -> Outcome {
    let refused = |error| Outcome::from(install_capture_failure_reply(error));
    let inherited = (host.environment)();
    let access = match release_access(offline, &inherited) {
        Ok(access) => access,
        Err(error) => return invalid_offline_reply(error).into(),
    };
    let homes = match xdg_homes(&inherited) {
        Ok(homes) => homes,
        Err(error) => return refused(error),
    };
    // Only a literal exact release may be rehearsed: the fork binds from the parsed target,
    // never from a version resolved later.
    let fork = match &target {
        InstallTarget::Named(role, Wanted::Exact(version)) => {
            let request = InstallRequest {
                release: Some((*role, version.clone())),
            };
            match ReleaseFork::for_request(&request, &inherited) {
                Ok(fork) => fork,
                Err(error) => return invalid_release_repo_reply(error, version).into(),
            }
        }
        _ => None,
    };
    let home = match &fork {
        Some(fork) => fork.cache_home(&homes.cache_home),
        None => homes.cache_home.clone(),
    };
    // One lazy client serves both the catalog and the exact source.
    let client = match access {
        ReleaseAccess::Online => Some((host.releases)(&inherited, fork.as_ref())),
        ReleaseAccess::Offline => None,
    };
    let source = match client.as_deref() {
        Some(client) => client as &dyn ReleaseSource,
        None => &OfflineSource,
    };
    let install_scope = |scope| run_install(scope, TARGET, &home, host.files, host.cache, source);
    let report = 'report: {
        // The one role left to resolve, or `None` for every selected one.
        let unresolved = match target {
            InstallTarget::Named(role, Wanted::Exact(version)) => {
                break 'report install_scope(InstallScope::Release(role, version));
            }
            InstallTarget::Named(role, Wanted::Latest) => Some((role, Resolution::Latest)),
            InstallTarget::Effective(role) => Some((role, Resolution::Effective)),
            InstallTarget::SelectedRoles => None,
        };
        let cwd = match (host.cwd)() {
            Ok(cwd) => cwd,
            Err(error) => return refused(CaptureError::WorkingDirectory(error)),
        };
        let env = DispatchEnv {
            cwd,
            config_home: homes.config_home,
            cache_home: homes.cache_home,
            target: TARGET,
            inherited: inherited.clone(),
        };
        let Some((role, resolution)) = unresolved else {
            break 'report install_scope(InstallScope::Selected(env));
        };
        let access = match client.as_deref() {
            Some(client) => Access::Online {
                catalog: client,
                source: client,
            },
            None => Access::Offline,
        };
        install_resolved(role, resolution, &env, host.files, host.cache, access)
    };
    match &fork {
        Some(fork) => rehearsal_reply(fork, &home, report),
        None => install_reply(report, &inherited),
    }
    .into()
}

/// Hands a legacy command, or `init`, to the Python CLI. Needs no XDG directory and no `HOME`.
fn legacy(request: LegacyRequest, verbose: bool, launched: SystemTime, host: Host) -> Outcome {
    let refused = |error| Outcome::from(capture_failure_reply(None, error));
    let launch_time = match launch_time(launched) {
        Ok(launch_time) => launch_time,
        Err(error) => return refused(error),
    };
    let cwd = match (host.cwd)() {
        Ok(cwd) => cwd,
        Err(error) => return refused(CaptureError::WorkingDirectory(error)),
    };
    let env = LegacyEnv {
        cwd,
        inherited: (host.environment)(),
        launch_time,
    };
    let mut process = Announcing::new(verbose, host.process, host.diagnostics);
    match run_legacy(request, &env, host.legacy, &mut process) {
        Ok(never) => match never {},
        Err(_) if process.failed => unwritten().into(),
        Err(error) => {
            let signal = match &error {
                LegacyError::Sync { status, .. } => status.signal(),
                _ => None,
            };
            Outcome {
                reply: legacy_failure_reply(error),
                signal,
            }
        }
    }
}

/// `launched` as decimal epoch seconds with a fraction.
fn launch_time(launched: SystemTime) -> Result<OsString, CaptureError> {
    let since = launched
        .duration_since(UNIX_EPOCH)
        .map_err(|_| CaptureError::Clock)?;
    Ok(format!("{}.{:09}", since.as_secs(), since.subsec_nanos()).into())
}

/// A [`Process`] that, when verbose, writes one launcher line before the replacement. The line
/// failing to be written stops the replacement.
struct Announcing<'a> {
    verbose: bool,
    process: &'a mut dyn Process,
    diagnostics: &'a mut dyn Write,
    failed: bool,
}

impl<'a> Announcing<'a> {
    fn new(verbose: bool, process: &'a mut dyn Process, diagnostics: &'a mut dyn Write) -> Self {
        Self {
            verbose,
            process,
            diagnostics,
            failed: false,
        }
    }

    fn announce(&mut self, request: &ExecRequest) -> io::Result<()> {
        let mut line = format!("winter: executing {}", request.executable.display());
        if let Some(cwd) = &request.cwd {
            line.push_str(&format!(" in {}", cwd.display()));
        }
        line.push('\n');
        self.diagnostics.write_all(line.as_bytes())?;
        self.diagnostics.flush()
    }
}

impl Process for Announcing<'_> {
    fn replace(&mut self, request: ExecRequest) -> io::Result<Infallible> {
        if self.verbose
            && let Err(error) = self.announce(&request)
        {
            self.failed = true;
            return Err(error);
        }
        self.process.replace(request)
    }
}

/// The reply once a launcher diagnostic could not be written: nothing more, and exit 1.
fn unwritten() -> Reply {
    Reply {
        stdout: Vec::new(),
        stderr: Vec::new(),
        exit_code: 1,
    }
}

/// Writes the reply and returns the process exit code; any stream failure yields `1`.
fn write_reply(reply: &Reply, out: &mut impl Write, err: &mut impl Write) -> u8 {
    if let Err(error) = out.write_all(&reply.stdout).and_then(|()| out.flush()) {
        let _ = writeln!(err, "winter: failed to write reply: {error}");
        let _ = err.flush();
        return 1;
    }
    if err
        .write_all(&reply.stderr)
        .and_then(|()| err.flush())
        .is_err()
    {
        return 1;
    }
    reply.exit_code
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;
    use std::process::ExitStatus;
    use std::rc::Rc;
    use std::time::Duration;

    use winter_platform::{
        CacheError, CatalogError, DefaultError, Entry, HeldEntry, InstallError, InstallOutcome,
        LockedDefaults, Publication, Published, Release, Removal, Role, SourceError, Version,
    };

    use super::*;

    const ID: CliIdentity = CliIdentity {
        version: "4.5.6-test",
    };

    struct FailWrite;
    impl Write for FailWrite {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("boom"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    struct FailFlush;
    impl Write for FailFlush {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            Ok(buf.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::other("boom"))
        }
    }

    fn reply(stdout: &str, stderr: &str, exit_code: u8) -> Reply {
        Reply {
            stdout: stdout.into(),
            stderr: stderr.into(),
            exit_code,
        }
    }

    #[test]
    fn success_writes_exact_bytes_and_returns_code() {
        for (r, code) in [(reply("out\n", "", 0), 0), (reply("", "usage\n", 2), 2)] {
            let (mut out, mut err) = (Vec::new(), Vec::new());
            assert_eq!(write_reply(&r, &mut out, &mut err), code);
            assert_eq!(out, r.stdout);
            assert_eq!(err, r.stderr);
        }
    }

    #[test]
    fn stdout_failure_returns_one_with_diagnostic_only() {
        let r = reply("out\n", "should-not-appear", 0);
        let mut err = Vec::new();
        assert_eq!(write_reply(&r, &mut FailWrite, &mut err), 1);
        let text = String::from_utf8(err).unwrap();
        assert!(text.contains("failed to write reply"));
        assert!(!text.contains("should-not-appear"));

        let mut err = Vec::new();
        assert_eq!(write_reply(&r, &mut FailFlush, &mut err), 1);
        let text = String::from_utf8(err).unwrap();
        assert!(text.contains("failed to write reply"));
        assert!(!text.contains("should-not-appear"));
    }

    #[test]
    fn stderr_failure_returns_one_and_writes_nothing_to_stdout() {
        let r = reply("", "usage\n", 2);
        let mut out = Vec::new();
        assert_eq!(write_reply(&r, &mut out, &mut FailWrite), 1);
        assert!(out.is_empty());
    }

    /// Every host effect, recorded in the order it happened.
    #[derive(Default)]
    struct Log(Rc<RefCell<Vec<String>>>);

    impl Log {
        fn push(&self, event: impl Into<String>) {
            self.0.borrow_mut().push(event.into());
        }

        fn events(&self) -> Vec<String> {
            self.0.borrow().clone()
        }
    }

    /// Selects hub 1.0.0 from `/work/.winterrc`, and serves `.1` as the user configuration.
    struct Files<'a>(&'a Log, Option<&'static str>);

    impl ConfigFiles for Files<'_> {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            self.0.push(format!("read {}", path.display()));
            if path == Path::new("/work/.winterrc") {
                return Ok(b"[versions]\nhub = \"1.0.0\"\n".to_vec());
            }
            if path == Path::new("/config/winter/config.toml")
                && let Some(user) = self.1
            {
                return Ok(user.into());
            }
            Err(io::ErrorKind::NotFound.into())
        }
    }

    fn release(cache: &str) -> PathBuf {
        Path::new(cache)
            .join("winter/versions/hub/1.0.0")
            .join(TARGET)
    }

    /// Caches hub 1.0.0 under `/cache`, and records each look, hold and release of it. When
    /// `.1`, the first look finds it absent, as before a fetch.
    struct View<'a>(&'a Log, bool);

    struct Retire<'a>(&'a Log);

    impl Retirement for Retire<'_> {
        fn begin(&self, home: &Path, release: &Release) -> Result<Box<dyn Removal>, CacheError> {
            self.0.push(format!(
                "retire {} {:?} {}",
                home.display(),
                release.role,
                release.version.as_str()
            ));
            Err(CacheError::Missing)
        }
    }

    impl<'a> CacheView for View<'a> {
        fn versions(
            &self,
            home: &Path,
            role: Role,
            _: &'static str,
        ) -> Result<Vec<Version>, CacheError> {
            self.0.push(format!("versions {} {role:?}", home.display()));
            let cached = home == Path::new("/cache") && role == Role::Hub;
            Ok(cached
                .then(|| Version::parse("1.0.0").unwrap())
                .into_iter()
                .collect())
        }

        fn inspect(&self, home: &Path, wanted: &Release) -> Result<Entry, CacheError> {
            let version = wanted.version.as_str();
            self.0.push(format!(
                "inspect {} {:?} {version}",
                home.display(),
                wanted.role
            ));
            if self.1
                || home != Path::new("/cache")
                || wanted.role != Role::Hub
                || version != "1.0.0"
            {
                return Ok(Entry::Absent);
            }
            Ok(Entry::Ready(release("/cache").join("winter-hub")))
        }

        fn hold(&self, home: &Path, wanted: &Release) -> Result<Box<dyn HeldEntry>, CacheError> {
            self.0.push(format!("hold {}", home.display()));
            if home != Path::new("/cache") || wanted.version.as_str() != "1.0.0" {
                return Err(CacheError::Missing);
            }
            Ok(Box::new(Held {
                release: wanted.clone(),
                executable: release("/cache").join("winter-hub"),
                log: self.0.0.clone(),
            }))
        }
    }

    struct Held {
        release: Release,
        executable: PathBuf,
        log: Rc<RefCell<Vec<String>>>,
    }

    impl HeldEntry for Held {
        fn release(&self) -> &Release {
            &self.release
        }

        fn executable(&self) -> &Path {
            &self.executable
        }

        fn manifest(&self) -> &dyn ConfigFiles {
            &Manifest
        }
    }

    impl Drop for Held {
        fn drop(&mut self) {
            self.log.borrow_mut().push("unhold".to_owned());
        }
    }

    /// The held entry's manifest.
    struct Manifest;

    impl ConfigFiles for Manifest {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            assert_eq!(path, release("/cache").join("component.toml"));
            let manifest = format!(
                "role = \"hub\"\nversion = \"1.0.0\"\ntarget = \"{TARGET}\"\n\
                 handoff = 1\nexecutable = \"winter-hub\"\n"
            );
            Ok(manifest.into_bytes())
        }
    }

    /// Records what it is given, then answers with `fail` or a request for `/venv/winter`.
    struct Setup<'a> {
        log: &'a Log,
        seen: Vec<(LegacyRequest, LegacyEnv)>,
        fail: Option<LegacyError>,
    }

    impl LegacySetup for Setup<'_> {
        fn prepare(
            &mut self,
            request: LegacyRequest,
            env: &LegacyEnv,
        ) -> Result<ExecRequest, LegacyError> {
            self.log.push("setup");
            self.seen.push((request, env.clone()));
            match self.fail.take() {
                Some(error) => Err(error),
                None => Ok(ExecRequest {
                    executable: "/venv/winter".into(),
                    args: vec![],
                    cwd: Some("/ws/tools/winter-cli".into()),
                    env: vec![],
                    inherited_fds: vec![],
                }),
            }
        }
    }

    /// Records each request and fails as a missing executable does.
    struct Recording<'a> {
        log: &'a Log,
        seen: Vec<ExecRequest>,
    }

    impl Process for Recording<'_> {
        fn replace(&mut self, request: ExecRequest) -> io::Result<Infallible> {
            self.log.push("replace");
            self.seen.push(request);
            Err(io::ErrorKind::NotFound.into())
        }
    }

    /// The version the cache double finds absent and asks its source for.
    const ABSENT: &str = "3.0.0";

    /// Records each release and cache home, and finds every release present but [`ABSENT`].
    /// When `.1`, it fetches hub 1.0.0 instead, without syncing its directory.
    struct Cache<'a>(&'a Log, bool);

    impl VersionCache for Cache<'_> {
        fn install(
            &self,
            release: &Release,
            cache_home: &Path,
            source: &dyn ReleaseSource,
        ) -> Result<InstallOutcome, InstallError> {
            self.0.push(format!(
                "cache {:?} {} in {}",
                release.role,
                release.version.as_str(),
                cache_home.display()
            ));
            if self.1 && release.version.as_str() == "1.0.0" {
                return Ok(InstallOutcome::Fetched {
                    sync_warning: Some(io::Error::other("sync-cause")),
                });
            }
            if release.version.as_str() != ABSENT {
                return Ok(InstallOutcome::AlreadyPresent);
            }
            match source.checksum(release) {
                Ok(_) => panic!("an absent release was fetched"),
                Err(cause) => Err(InstallError::Source {
                    release: release.clone(),
                    cause,
                }),
            }
        }
    }

    /// The online source: it has no release to give. Its catalog lists hub 2.0.0 and 1.0.0,
    /// or only 1.0.0 when `.1`.
    struct UnusedSource(Rc<RefCell<Vec<String>>>, bool);

    impl ReleaseCatalog for UnusedSource {
        fn releases(&self, role: Role, _: &'static str) -> Result<Vec<Published>, CatalogError> {
            self.0.borrow_mut().push(format!("catalog {role:?}"));
            let published: &[&str] = if self.1 {
                &["1.0.0"]
            } else {
                &["1.0.0", "2.0.0"]
            };
            Ok(published
                .iter()
                .map(|version| Published {
                    version: Version::parse(version).unwrap(),
                    prerelease: false,
                })
                .collect())
        }
    }

    impl ReleaseSource for UnusedSource {
        fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
            Err(SourceError::UnknownVersion {
                repository: "c5xlabs/winter-fleet".to_owned(),
            })
        }

        fn download(&self, _: &Release, _: &mut dyn Write) -> Result<String, SourceError> {
            panic!("the source was called");
        }
    }

    /// How the user configuration double answers once locked.
    #[derive(Clone, Copy, Default, PartialEq)]
    enum Store {
        /// Empty, and every store commits.
        #[default]
        Commits,
        /// Empty, and every store commits without syncing its directory.
        Unsynced,
        /// Empty, and every store fails before its rename.
        Fails,
        /// It already selects hub 1.0.0, as a competing first run left it.
        Won,
    }

    /// A user configuration, holding `.2` when there is one, that records each lock and store.
    struct Defaults<'a>(&'a Log, Store, Option<&'static str>);

    impl UserDefaults for Defaults<'_> {
        fn lock(&self, home: &Path, _: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError> {
            self.0.push(format!("lock {}", home.display()));
            Ok(Box::new(Locked(self.0.0.clone(), self.1, self.2)))
        }
    }

    struct Locked(Rc<RefCell<Vec<String>>>, Store, Option<&'static str>);

    impl LockedDefaults for Locked {
        fn read(&self) -> Result<Option<Vec<u8>>, DefaultError> {
            let won = (self.1 == Store::Won).then_some("[versions]\nhub = \"1.0.0\"\n");
            Ok(won.or(self.2).map(Into::into))
        }

        fn store(
            &mut self,
            role: Role,
            expected: Option<&Version>,
            next: Option<&Version>,
        ) -> Result<Publication, DefaultError> {
            let name = |version: Option<&Version>| version.map_or("-", Version::as_str).to_owned();
            self.0
                .borrow_mut()
                .push(format!("store {role:?} {} {}", name(expected), name(next)));
            match self.1 {
                Store::Fails => Err(DefaultError::Io(
                    "/config/winter/config.toml".into(),
                    io::Error::other("save-cause"),
                )),
                Store::Unsynced => Ok(Publication::CommittedWithWarning(
                    "/config/winter".into(),
                    io::Error::other("durability-cause"),
                )),
                _ => Ok(Publication::Committed),
            }
        }
    }

    struct Ran {
        outcome: Outcome,
        events: Vec<String>,
        setup: Vec<(LegacyRequest, LegacyEnv)>,
        replaced: Vec<ExecRequest>,
        diagnostics: String,
    }

    struct Scenario {
        cwd: Option<&'static str>,
        env: Vec<(OsString, OsString)>,
        fail: Option<LegacyError>,
        launched: SystemTime,
        unwritable: bool,
        /// Hub 1.0.0 is absent until the cache fetches it.
        fetched: bool,
        /// The catalog's latest stable release is 1.0.0 rather than 2.0.0.
        latest_cached: bool,
        store: Store,
        /// The user configuration, when there is one.
        user: Option<&'static str>,
    }

    impl Default for Scenario {
        fn default() -> Self {
            Self {
                cwd: Some("/work"),
                env: entries(&[("XDG_CONFIG_HOME", "/config"), ("XDG_CACHE_HOME", "/cache")]),
                fail: None,
                launched: UNIX_EPOCH + Duration::new(1_700_000_000, 5_000),
                unwritable: false,
                fetched: false,
                latest_cached: false,
                store: Store::default(),
                user: None,
            }
        }
    }

    fn entries(pairs: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        pairs
            .iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }

    impl Scenario {
        fn run(self, args: &[&str]) -> Ran {
            let log = Log::default();
            let mut cwd = || {
                log.push("cwd");
                self.cwd
                    .map(PathBuf::from)
                    .ok_or_else(|| io::Error::other("cwd-cause"))
            };
            let mut environment = || {
                log.push("environment");
                self.env.clone()
            };
            let mut setup = Setup {
                log: &log,
                seen: vec![],
                fail: self.fail,
            };
            let mut process = Recording {
                log: &log,
                seen: vec![],
            };
            let mut written = Vec::new();
            let mut broken = FailWrite;
            let mut releases = |_: &[(OsString, OsString)], fork: Option<&ReleaseFork>| {
                log.push(match fork {
                    Some(fork) => {
                        format!("releases {:?} {}", fork.role(), fork.repository())
                    }
                    None => "releases".to_owned(),
                });
                Box::new(UnusedSource(log.0.clone(), self.latest_cached)) as Box<dyn ReleaseClient>
            };
            let cache = Cache(&log, self.fetched);
            let view = View(&log, self.fetched);
            let defaults = Defaults(&log, self.store, self.user);
            let host = Host {
                cwd: &mut cwd,
                environment: &mut environment,
                files: &Files(&log, self.user),
                legacy: &mut setup,
                process: &mut process,
                diagnostics: if self.unwritable {
                    &mut broken
                } else {
                    &mut written
                },
                releases: &mut releases,
                cache: &cache,
                view: &view,
                retirement: &Retire(&log),
                defaults: &defaults,
            };
            let argv = std::iter::once("winter")
                .chain(args.iter().copied())
                .map(OsString::from)
                .collect();
            let outcome = run(argv, self.launched, ID, host);
            Ran {
                outcome,
                events: log.events(),
                setup: setup.seen,
                replaced: process.seen,
                diagnostics: String::from_utf8(written).unwrap(),
            }
        }
    }

    #[test]
    fn uninstall_captures_inputs_without_constructing_a_release_client() {
        for args in [
            &["uninstall", "hub", "1.0.0"][..],
            &["--offline", "uninstall", "hub", "1.0.0"],
        ] {
            let ran = Scenario::default().run(args);
            assert_eq!(ran.outcome.reply.exit_code, 1);
            assert!(ran.events.iter().any(|event| event.starts_with("retire ")));
            assert!(!ran.events.iter().any(|event| event.starts_with("releases")));
        }
    }

    fn stderr(ran: &Ran) -> String {
        String::from_utf8_lossy(&ran.outcome.reply.stderr).into_owned()
    }

    fn count(ran: &Ran, event: &str) -> usize {
        ran.events.iter().filter(|seen| *seen == event).count()
    }

    #[test]
    fn foundation_routes_and_usage_errors_touch_no_host_effect() {
        for (args, code) in [
            (&[][..], 0),
            (&["-v"], 0),
            (&["--verbose"], 0),
            (&["-h"], 0),
            (&["--help"], 0),
            (&["-V"], 0),
            (&["--version"], 0),
            (&["-vV"], 0),
            (&["-v", "--version"], 0),
            (&["--offline"], 0),
            (&["--offline", "--offline", "-v", "--help"], 0),
            (&["--offline", "install", "--help"], 0),
            (&["--offline", "--version"], 0),
            (&["--offline", "unknown"], 2),
            (&["--offline", "install", "hub", "v1"], 2),
            (&["unknown"], 2),
            (&["--winter"], 2),
            (&["--winter=x"], 2),
            (&["--winter=x", "hub"], 2),
            (&["which", "--help"], 0),
            (&["--offline", "which", "hub", "-h"], 0),
            (&["which"], 2),
            (&["which", "fleet"], 2),
            (&["which", "hub", "extra"], 2),
            (&["--winter=x", "which", "hub"], 2),
            (&["list", "--help"], 0),
            (&["--offline", "list", "hub", "--available", "-h"], 0),
            (&["list", "--available"], 2),
            (&["list", "fleet"], 2),
            (&["list", "hub", "extra"], 2),
            (&["--winter=x", "list"], 2),
            (&["run", "--help"], 0),
            (&["--offline", "run", "hub", "1.0.0", "-h", "--", "x"], 0),
            (&["run", "hub", "1.0.0"], 2),
            (&["run", "hub", "--"], 2),
            (&["run", "--"], 2),
            (&["run", "hub", "latest", "--"], 2),
            (&["run", "hub", "v1.0.0", "--"], 2),
            (&["run", "fleet", "1.0.0", "--"], 2),
            (&["run", "hub", "1.0.0", "extra", "--"], 2),
            (&["--winter=x", "run", "hub", "1.0.0", "--"], 2),
            (&["current", "--help"], 0),
            (&["--offline", "current", "-h"], 0),
            (&["current", "hub"], 2),
            (&["current", "--all"], 2),
            (&["--winter=x", "current"], 2),
            (&["use", "--help"], 0),
            (&["--offline", "use", "hub", "latest", "-h"], 0),
            (&["use"], 2),
            (&["use", "hub"], 2),
            (&["use", "fleet", "1.0.0"], 2),
            (&["use", "hub", "--local", "1.0.0"], 2),
            (&["use", "hub", "latest", "--local"], 2),
            (&["use", "hub", "1.0.0", "--clear"], 2),
            (&["use", "hub", "--clear", "latest"], 2),
            (&["use", "hub", "v1.0.0"], 2),
            (&["use", "hub", "1.0"], 2),
            (&["--winter=x", "use", "hub", "--clear"], 2),
            (&["update", "--help"], 0),
            (&["--offline", "update", "hub", "--check", "-h"], 0),
            (&["update", "fleet"], 2),
            (&["update", "hub", "runner"], 2),
            (&["update", "--local"], 2),
            (&["update", "--force"], 2),
            (&["--winter=x", "update"], 2),
        ] {
            let scenario = Scenario {
                cwd: None,
                env: vec![],
                ..Scenario::default()
            };
            let ran = scenario.run(args);
            assert_eq!(ran.outcome.reply.exit_code, code, "{args:?}");
            assert!(ran.events.is_empty(), "{args:?}: {:?}", ran.events);
            assert!(ran.diagnostics.is_empty(), "{args:?}");
            assert_eq!(ran.outcome.signal, None);
        }
    }

    #[cfg(feature = "dev-sample")]
    #[test]
    fn the_sample_captures_only_the_environment_and_writes_no_verbose_line() {
        let scenario = Scenario {
            cwd: None,
            env: entries(&[("WINTER_DEV_SAMPLE_PATH", "/opt/sample")]),
            ..Scenario::default()
        };
        let ran = scenario.run(&["-v", "sample", "x"]);
        assert_eq!(ran.events, ["environment", "replace"]);
        assert!(ran.diagnostics.is_empty());
        assert_eq!(ran.replaced[0].args, ["x"]);
    }

    #[test]
    fn a_closed_stream_rejects_bytes_and_accepts_an_empty_reply() {
        let mut out = Inherited(None);
        let mut err = Vec::new();
        assert_eq!(write_reply(&reply("out", "", 0), &mut out, &mut err), 1);
        let mut err = Inherited(None);
        assert_eq!(write_reply(&reply("", "", 0), &mut out, &mut err), 0);
        assert_eq!(write_reply(&reply("", "usage", 2), &mut out, &mut err), 1);
    }

    #[test]
    fn modern_captures_once_and_hands_the_inputs_to_dispatch() {
        let mut scenario = Scenario::default();
        let native = OsString::from_vec(b"\xff".to_vec());
        scenario.env.push(("PROBE".into(), native.clone()));
        let inherited = scenario.env.clone();

        let ran = scenario.run(&["hub", "--flag", "-v"]);

        assert_eq!(count(&ran, "cwd"), 1);
        assert_eq!(count(&ran, "environment"), 1);
        assert!(ran.setup.is_empty());
        let [exec] = &ran.replaced[..] else {
            panic!("expected one replacement: {:?}", ran.events);
        };
        assert_eq!(exec.executable, release("/cache").join("winter-hub"));
        assert_eq!(exec.args, ["--flag", "-v"]);
        let mut expected = inherited;
        expected.push(("WINTER_INVOKED_AS".into(), "winter hub".into()));
        assert_eq!(exec.env, expected);
        assert_eq!(count(&ran, "hold /cache"), 1);
        assert!(
            ran.events
                .iter()
                .all(|event| !event.ends_with("component.toml")),
            "{:?}",
            ran.events
        );
        // The recorder fails as a missing file does.
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(ran.diagnostics.is_empty());
    }

    #[test]
    fn modern_holds_the_entry_across_one_replacement_and_releases_it_when_that_fails() {
        let ran = Scenario::default().run(&["hub"]);
        let held = ran
            .events
            .iter()
            .position(|event| event == "hold /cache")
            .unwrap();
        assert_eq!(ran.events[held..], ["hold /cache", "replace", "unhold"]);
        assert_eq!(ran.replaced.len(), 1);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        let text = stderr(&ran);
        assert!(text.contains("cannot replace the process"), "{text}");
    }

    #[test]
    fn modern_derives_its_directories_from_the_same_snapshot() {
        let scenario = Scenario {
            cwd: Some("/elsewhere"),
            env: entries(&[("HOME", "/h"), ("XDG_CONFIG_HOME", "relative")]),
            ..Scenario::default()
        };
        let ran = scenario.run(&["--offline", "hub"]);
        assert_eq!(count(&ran, "environment"), 1);
        assert!(
            ran.events
                .contains(&"read /h/.config/winter/config.toml".to_owned()),
            "{:?}",
            ran.events
        );
        assert_eq!(ran.outcome.reply.exit_code, 127);
    }

    #[test]
    fn legacy_captures_once_without_xdg_or_home() {
        let scenario = Scenario {
            env: entries(&[("PATH", "/bin"), ("WINTER_LAUNCH_TIME", "1")]),
            ..Scenario::default()
        };
        let inherited = scenario.env.clone();

        let ran = scenario.run(&["--winter=src", "-v", "init", "--json"]);

        assert_eq!(
            ran.events,
            ["cwd", "environment", "setup", "replace"],
            "legacy reads no selection file"
        );
        let [(request, env)] = &ran.setup[..] else {
            panic!("expected one setup");
        };
        assert_eq!(request.args, ["-v", "init", "--json"]);
        assert_eq!(request.source_override, Some(PathBuf::from("src")));
        assert_eq!(request.init_index, Some(1));
        assert_eq!(
            *env,
            LegacyEnv {
                cwd: "/work".into(),
                inherited,
                launch_time: "1700000000.000005000".into(),
            }
        );
        assert_eq!(ran.outcome.reply.exit_code, 127);
    }

    #[test]
    fn capture_failures_exit_126_and_reach_no_adapter() {
        let no_cwd = || Scenario {
            cwd: None,
            ..Scenario::default()
        };
        let no_home = || Scenario {
            env: vec![],
            ..Scenario::default()
        };
        let early = || Scenario {
            launched: UNIX_EPOCH - Duration::from_secs(1),
            ..Scenario::default()
        };
        for (scenario, args, prefix, cause) in [
            (no_cwd(), "hub", "winter: cannot run hub: ", "cwd-cause"),
            (no_home(), "hub", "winter: cannot run hub: ", "HOME"),
            (
                no_cwd(),
                "ws",
                "winter: cannot run legacy workspace: ",
                "cwd-cause",
            ),
            (
                early(),
                "ws",
                "winter: cannot run legacy workspace: ",
                "clock",
            ),
        ] {
            let ran = scenario.run(&["-v", args]);
            let text = stderr(&ran);
            assert_eq!(ran.outcome.reply.exit_code, 126, "{text}");
            assert!(text.starts_with(prefix) && text.contains(cause), "{text}");
            assert!(ran.setup.is_empty() && ran.replaced.is_empty());
            assert!(ran.events.iter().all(|event| !event.starts_with("read")));
        }
    }

    #[test]
    fn verbosity_writes_one_line_before_the_replacement() {
        for (args, line) in [
            (
                &["-v", "hub"][..],
                format!(
                    "winter: executing {}\n",
                    release("/cache").join("winter-hub").display()
                ),
            ),
            (
                &["--verbose", "ws"],
                "winter: executing /venv/winter in /ws/tools/winter-cli\n".to_owned(),
            ),
            (&["hub", "-v"], String::new()),
        ] {
            let ran = Scenario::default().run(args);
            assert_eq!(ran.diagnostics, line, "{args:?}");
            assert_eq!(ran.replaced.len(), 1);
            assert!(ran.outcome.reply.stdout.is_empty());
        }
    }

    #[test]
    fn an_unwritable_verbose_line_exits_one_without_replacing() {
        for args in [["-v", "hub"], ["-v", "ws"]] {
            let scenario = Scenario {
                unwritable: true,
                ..Scenario::default()
            };
            let ran = scenario.run(&args);
            assert!(ran.replaced.is_empty(), "{args:?}");
            assert_eq!(ran.outcome.reply, unwritten());
        }
    }

    #[test]
    fn only_a_signalled_synchronizer_asks_for_its_signal() {
        let sync = |raw| LegacyError::Sync {
            executable: "/bin/uv".into(),
            status: ExitStatus::from_raw(raw),
        };
        // A raw wait status: an exit code is in the high byte, a signal in the low one.
        const SIGTERM: i32 = 15;
        for (error, signal, code) in [
            (sync(SIGTERM), Some(SIGTERM), 143),
            (sync(3 << 8), None, 3),
            (LegacyError::NoWorkspace, None, 1),
        ] {
            let scenario = Scenario {
                fail: Some(error),
                ..Scenario::default()
            };
            let ran = scenario.run(&["ws"]);
            assert_eq!(ran.outcome.signal, signal);
            assert_eq!(ran.outcome.reply.exit_code, code);
            assert!(ran.replaced.is_empty());
        }
    }

    #[test]
    fn which_captures_once_holds_and_drops_the_entry_and_writes_the_path() {
        for args in [&["which", "hub"][..], &["--offline", "-v", "which", "hub"]] {
            let ran = Scenario::default().run(args);
            assert_eq!(count(&ran, "environment"), 1, "{args:?}");
            assert_eq!(count(&ran, "cwd"), 1, "{args:?}");
            let held = ran
                .events
                .iter()
                .position(|event| event == "hold /cache")
                .unwrap();
            assert_eq!(ran.events[held..], ["hold /cache", "unhold"], "{args:?}");
            assert!(
                ran.events
                    .iter()
                    .all(|e| e != "releases" && !e.starts_with("cache"))
            );
            assert!(ran.replaced.is_empty() && ran.setup.is_empty() && ran.diagnostics.is_empty());
            let mut path = release("/cache")
                .join("winter-hub")
                .into_os_string()
                .into_vec();
            path.push(b'\n');
            assert_eq!(ran.outcome.reply.stdout, path);
            assert!(ran.outcome.reply.stderr.is_empty());
            assert_eq!(ran.outcome.reply.exit_code, 0);
        }
    }

    #[test]
    fn which_refuses_an_unselected_role_with_exit_1_and_empty_stdout() {
        let ran = Scenario::default().run(&["which", "runner"]);
        assert_eq!(ran.outcome.reply.exit_code, 1);
        assert!(ran.outcome.reply.stdout.is_empty());
        assert!(stderr(&ran).starts_with("winter: cannot locate runner: no version is selected"));
        assert!(ran.events.iter().all(|event| !event.starts_with("hold")));
    }

    #[test]
    fn which_capture_failures_exit_126_and_reach_no_adapter() {
        let no_cwd = Scenario {
            cwd: None,
            ..Scenario::default()
        };
        let no_home = Scenario {
            env: vec![],
            ..Scenario::default()
        };
        for (scenario, cause) in [(no_cwd, "cwd-cause"), (no_home, "HOME")] {
            let ran = scenario.run(&["which", "hub"]);
            let text = stderr(&ran);
            assert_eq!(ran.outcome.reply.exit_code, 126, "{text}");
            assert!(ran.outcome.reply.stdout.is_empty());
            assert!(text.starts_with("winter: cannot locate hub: ") && text.contains(cause));
            assert!(ran.events.iter().all(|e| e == "environment" || e == "cwd"));
        }
        let scenario = Scenario {
            env: entries(&[
                ("XDG_CONFIG_HOME", "/c"),
                ("XDG_CACHE_HOME", "/cache"),
                ("WINTER_OFFLINE", "yes"),
            ]),
            ..Scenario::default()
        };
        let ran = scenario.run(&["which", "hub"]);
        assert_eq!(ran.events, ["environment"]);
        assert_eq!(ran.outcome.reply.exit_code, 2);
    }

    #[test]
    fn an_unwritable_which_path_exits_1() {
        let ran = Scenario::default().run(&["which", "hub"]);
        let mut err = Vec::new();
        assert_eq!(write_reply(&ran.outcome.reply, &mut FailWrite, &mut err), 1);
        assert!(
            String::from_utf8(err)
                .unwrap()
                .starts_with("winter: failed to write reply")
        );
    }

    #[test]
    fn a_local_listing_captures_once_reads_no_release_client_and_inspects_each_version_once() {
        for args in [&["list"][..], &["--offline", "list", "hub"]] {
            let ran = Scenario::default().run(args);
            assert_eq!(count(&ran, "environment"), 1, "{args:?}");
            assert_eq!(count(&ran, "cwd"), 1, "{args:?}");
            assert_eq!(count(&ran, "inspect /cache Hub 1.0.0"), 1, "{args:?}");
            assert!(
                ran.events.iter().all(|e| !e.starts_with("releases")
                    && !e.starts_with("catalog")
                    && !e.starts_with("hold")
                    && !e.starts_with("cache")),
                "{:?}",
                ran.events
            );
            assert!(ran.replaced.is_empty() && ran.setup.is_empty());
            let text = String::from_utf8(ran.outcome.reply.stdout.clone()).unwrap();
            assert!(
                text.contains("hub 1.0.0 installed selected directory /work/.winterrc\n"),
                "{text}"
            );
            assert_eq!(ran.outcome.reply.exit_code, 0, "{}", stderr(&ran));
        }
        let ran = Scenario::default().run(&["list"]);
        let text = String::from_utf8(ran.outcome.reply.stdout).unwrap();
        assert_eq!(
            text,
            "workspace - unselected\nworkspace none installed\n\
             hub 1.0.0 installed selected directory /work/.winterrc\n\
             runner - unselected\nrunner none installed\n"
        );
    }

    #[test]
    fn current_inspects_only_the_selected_entry_and_reads_no_release_client_or_default_writer() {
        for args in [&["current"][..], &["--offline", "current"]] {
            let ran = Scenario::default().run(args);
            assert_eq!(count(&ran, "environment"), 1, "{args:?}");
            assert_eq!(count(&ran, "cwd"), 1, "{args:?}");
            let inspected: Vec<_> = ran
                .events
                .iter()
                .filter(|e| e.starts_with("inspect") || e.starts_with("versions"))
                .collect();
            assert_eq!(inspected, ["inspect /cache Hub 1.0.0"], "{args:?}");
            assert!(
                ran.events.iter().all(|e| !e.starts_with("releases")
                    && !e.starts_with("catalog")
                    && !e.starts_with("hold")
                    && !e.starts_with("lock")
                    && !e.starts_with("store")
                    && !e.starts_with("cache")),
                "{:?}",
                ran.events
            );
            assert!(ran.replaced.is_empty() && ran.setup.is_empty());
            assert_eq!(
                String::from_utf8(ran.outcome.reply.stdout).unwrap(),
                "workspace - unselected (first online run resolves latest stable)\n\
                 hub 1.0.0 directory /work/.winterrc installed\n\
                 runner - unselected (first online run resolves latest stable)\n"
            );
            assert_eq!(ran.outcome.reply.exit_code, 0);
        }
        let no_home = Scenario {
            env: vec![],
            ..Scenario::default()
        };
        let ran = no_home.run(&["current"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(
            stderr(&ran).starts_with("winter: cannot inspect: "),
            "{}",
            stderr(&ran)
        );
    }

    #[test]
    fn an_available_listing_builds_one_client_for_its_catalog_and_reads_no_selection() {
        let ran = Scenario::default().run(&["list", "hub", "--available"]);
        assert_eq!(
            ran.events,
            [
                "environment",
                "cwd",
                "releases",
                "catalog Hub",
                "versions /cache Hub",
                "inspect /cache Hub 1.0.0"
            ]
        );
        assert_eq!(
            ran.outcome.reply.stdout,
            b"hub 2.0.0 stable\nhub 1.0.0 stable installed\n"
        );
        assert_eq!(ran.outcome.reply.exit_code, 0);

        let ran = Scenario::default().run(&["--offline", "list", "hub", "--available"]);
        assert_eq!(ran.events, ["environment", "cwd"]);
        assert_eq!(ran.outcome.reply.exit_code, 1);
        assert!(ran.outcome.reply.stdout.is_empty());
        assert!(
            stderr(&ran)
                .starts_with("winter: cannot list hub: release information requires online access")
        );
    }

    #[test]
    fn list_capture_failures_exit_126() {
        let no_home = Scenario {
            env: vec![],
            ..Scenario::default()
        };
        let ran = no_home.run(&["list"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(
            stderr(&ran).starts_with("winter: cannot list: "),
            "{}",
            stderr(&ran)
        );
        let no_cwd = Scenario {
            cwd: None,
            ..Scenario::default()
        };
        let ran = no_cwd.run(&["list", "hub"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(stderr(&ran).starts_with("winter: cannot list hub: "));
        let no_home = Scenario {
            env: vec![],
            ..Scenario::default()
        };
        let ran = no_home.run(&["list", "hub", "--available"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert_eq!(ran.events, ["environment", "cwd"]);
        let no_cwd = Scenario {
            cwd: None,
            ..Scenario::default()
        };
        let ran = no_cwd.run(&["list", "hub", "--available"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(stderr(&ran).starts_with("winter: cannot list hub: "));
        assert_eq!(ran.events, ["environment", "cwd"]);
    }

    #[test]
    fn use_captures_once_and_reports_the_saved_version_and_the_overriding_file() {
        let ran = Scenario::default().run(&["use", "hub", "1.0.0"]);
        assert_eq!(
            ran.events,
            [
                "environment",
                "cwd",
                "releases",
                "read /.winterrc",
                "read /work/.winterrc",
                "read /config/winter/config.toml",
                "inspect /cache Hub 1.0.0",
                "hold /cache",
                "lock /config",
                "read /.winterrc",
                "read /work/.winterrc",
                "store Hub - 1.0.0",
                "unhold"
            ]
        );
        assert_eq!(ran.outcome.reply.stdout, b"hub default 1.0.0\n");
        assert_eq!(
            stderr(&ran),
            "winter: hub 1.0.0 still selected by directory /work/.winterrc\n"
        );
        assert_eq!(ran.outcome.reply.exit_code, 0);
        assert!(ran.replaced.is_empty() && ran.setup.is_empty());

        let ran = Scenario::default().run(&["--offline", "use", "hub", "1.0.0"]);
        assert!(!ran.events.iter().any(|e| e.starts_with("releases")));
        assert_eq!(count(&ran, "store Hub - 1.0.0"), 1);
        assert_eq!(ran.outcome.reply.exit_code, 0);
    }

    #[test]
    fn a_clear_builds_no_release_client_and_reaches_no_cache() {
        for args in [
            &["use", "hub", "--clear"][..],
            &["--offline", "use", "hub", "--clear"],
        ] {
            let ran = Scenario::default().run(args);
            assert_eq!(
                ran.events,
                [
                    "environment",
                    "cwd",
                    "read /.winterrc",
                    "read /work/.winterrc",
                    "read /config/winter/config.toml",
                    "lock /config",
                    "read /.winterrc",
                    "read /work/.winterrc",
                    "store Hub - -"
                ],
                "{args:?}"
            );
            assert_eq!(ran.outcome.reply.stdout, b"hub default cleared\n");
            assert_eq!(ran.outcome.reply.exit_code, 0);
        }
    }

    #[test]
    fn offline_latest_makes_no_request_and_writes_nothing() {
        let ran = Scenario::default().run(&["--offline", "use", "hub", "latest"]);
        assert_eq!(
            ran.events,
            [
                "environment",
                "cwd",
                "read /.winterrc",
                "read /work/.winterrc",
                "read /config/winter/config.toml"
            ]
        );
        assert_eq!(ran.outcome.reply.exit_code, 1);
        assert!(ran.outcome.reply.stdout.is_empty());
        assert!(
            stderr(&ran)
                .starts_with("winter: cannot use hub: release information requires online access")
        );

        let ran = Scenario::default().run(&["use", "hub", "latest"]);
        let catalog = ran.events.iter().position(|e| e == "catalog Hub").unwrap();
        assert_eq!(ran.events[catalog + 1], "inspect /cache Hub 2.0.0");
        assert_eq!(count(&ran, "cache Hub 2.0.0 in /cache"), 1);
        assert!(!ran.events.iter().any(|e| e.starts_with("lock")));
        assert_eq!(ran.outcome.reply.exit_code, 1);
    }

    #[test]
    fn use_capture_failures_exit_126() {
        let no_home = Scenario {
            env: vec![],
            ..Scenario::default()
        };
        let ran = no_home.run(&["use", "hub", "latest"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(stderr(&ran).starts_with("winter: cannot use hub: "));
        assert!(!ran.events.iter().any(|e| e.starts_with("releases")));
        let no_cwd = Scenario {
            cwd: None,
            ..Scenario::default()
        };
        let ran = no_cwd.run(&["use", "hub", "--clear"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert_eq!(ran.events, ["environment", "cwd"]);
    }

    fn defaulted() -> Scenario {
        Scenario {
            user: Some("[versions]\nhub = \"1.0.0\"\n"),
            ..Scenario::default()
        }
    }

    #[test]
    fn update_captures_once_and_builds_one_client_without_a_fork() {
        let ran = defaulted().run(&["update", "--check"]);
        assert_eq!(
            ran.events,
            [
                "environment",
                "cwd",
                "releases",
                "read /work/.winter/config.toml",
                "read /.winter/config.toml",
                "read /.winterrc",
                "read /work/.winterrc",
                "read /config/winter/config.toml",
                "catalog Hub"
            ]
        );
        assert_eq!(ran.outcome.reply.stdout, b"hub 1.0.0 -> 2.0.0 available\n");
        assert_eq!(ran.outcome.reply.exit_code, 0);
        assert!(ran.replaced.is_empty() && ran.setup.is_empty());

        let ran = defaulted().run(&["update"]);
        assert_eq!(count(&ran, "releases"), 1);
        assert_eq!(count(&ran, "cache Hub 2.0.0 in /cache"), 1);
        assert_eq!(ran.outcome.reply.exit_code, 1);
        assert!(stderr(&ran).starts_with("winter: cannot update hub 2.0.0: "));
    }

    #[test]
    fn an_offline_update_builds_no_release_client() {
        for args in [
            &["--offline", "update"][..],
            &["--offline", "update", "hub", "--check"],
        ] {
            let ran = defaulted().run(args);
            assert!(!ran.events.iter().any(|e| e.starts_with("releases")));
            assert!(!ran.events.iter().any(|e| e.starts_with("lock")));
            assert_eq!(ran.outcome.reply.exit_code, 1, "{args:?}");
            assert!(stderr(&ran).starts_with(
                "winter: cannot update hub: release information requires online access"
            ));
        }
    }

    #[test]
    fn update_capture_failures_exit_126() {
        let no_home = Scenario {
            env: vec![],
            ..Scenario::default()
        };
        let ran = no_home.run(&["update"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(stderr(&ran).starts_with("winter: cannot update: "));
        assert!(!ran.events.iter().any(|e| e.starts_with("releases")));
        let no_cwd = Scenario {
            cwd: None,
            ..Scenario::default()
        };
        let ran = no_cwd.run(&["update", "hub"]);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(stderr(&ran).starts_with("winter: cannot update hub: "));
        assert_eq!(ran.events, ["environment", "cwd"]);
    }

    #[test]
    fn install_route_captures_the_working_directory_for_every_form_but_named_exact() {
        for args in [
            &["install", "hub", "2.0.0"][..],
            &["-v", "install", "hub", "2.0.0"],
        ] {
            let ran = Scenario::default().run(args);
            assert_eq!(
                ran.events,
                ["environment", "releases", "cache Hub 2.0.0 in /cache"],
                "{args:?}"
            );
            assert_eq!(
                ran.outcome.reply,
                reply("hub 2.0.0 already-present\n", "", 0)
            );
            assert!(ran.diagnostics.is_empty() && ran.replaced.is_empty());
        }

        for args in [&["install"][..], &["install", "hub"]] {
            let ran = Scenario::default().run(args);
            assert_eq!(count(&ran, "environment"), 1, "{args:?}");
            assert_eq!(count(&ran, "cwd"), 1, "{args:?}");
            assert_eq!(count(&ran, "releases"), 1, "{args:?}");
            assert_eq!(count(&ran, "catalog Hub"), 0, "{args:?}");
            assert_eq!(count(&ran, "cache Hub 1.0.0 in /cache"), 1, "{args:?}");
            assert_eq!(count(&ran, "read /work/.winterrc"), 1, "{args:?}");
            assert_eq!(
                ran.outcome.reply,
                reply("hub 1.0.0 already-present\n", "", 0)
            );
        }
    }

    #[test]
    fn install_route_reads_the_catalog_only_for_latest_or_an_unselected_role() {
        let ran = Scenario::default().run(&["install", "hub", "latest"]);
        for event in [
            "cwd",
            "releases",
            "catalog Hub",
            "cache Hub 2.0.0 in /cache",
        ] {
            assert_eq!(count(&ran, event), 1, "{event}: {:?}", ran.events);
        }
        assert_eq!(ran.outcome.reply.stdout, b"hub 2.0.0 already-present\n");
        assert_eq!(ran.outcome.reply.exit_code, 0);
        assert!(stderr(&ran).contains("still selected"), "{}", stderr(&ran));

        let ran = Scenario::default().run(&["install", "runner"]);
        for event in ["cwd", "catalog Runner", "cache Runner 2.0.0 in /cache"] {
            assert_eq!(count(&ran, event), 1, "{event}: {:?}", ran.events);
        }
        assert_eq!(
            ran.outcome.reply,
            reply("runner 2.0.0 already-present\n", "", 0)
        );
    }

    #[test]
    fn install_route_reads_no_override_and_no_fork_home_for_an_unpinned_form() {
        for value in ["a/hub", "https://u:p@host/r"] {
            for args in [&["install", "hub"][..], &["install", "hub", "latest"]] {
                let ran = with(&[("WINTER_HUB_RELEASE_REPO", value)]).run(args);
                assert_eq!(count(&ran, "releases"), 1, "{value} {args:?}");
                assert!(
                    ran.events.iter().any(|event| event.ends_with(" in /cache")),
                    "{:?}",
                    ran.events
                );
                assert_eq!(ran.outcome.reply.exit_code, 0, "{value} {args:?}");
                assert!(!stderr(&ran).contains("rehearsal"), "{}", stderr(&ran));
            }
        }
    }

    #[test]
    fn install_route_capture_failures_exit_126_before_any_cache_call() {
        for args in [
            &["install"][..],
            &["install", "hub"],
            &["install", "hub", "latest"],
            &["install", "hub", "2.0.0"],
        ] {
            let scenario = Scenario {
                env: vec![],
                ..Scenario::default()
            };
            let ran = scenario.run(args);
            assert_eq!(ran.events, ["environment"], "{args:?}");
            assert_eq!(ran.outcome.reply.exit_code, 126);
            assert!(ran.outcome.reply.stdout.is_empty());
            let text = stderr(&ran);
            assert!(text.starts_with("winter: cannot install: HOME"), "{text}");
        }

        for args in [
            &["install"][..],
            &["install", "hub"],
            &["install", "hub", "latest"],
        ] {
            let scenario = Scenario {
                cwd: None,
                ..Scenario::default()
            };
            let ran = scenario.run(args);
            assert_eq!(ran.events, ["environment", "releases", "cwd"], "{args:?}");
            assert_eq!(ran.outcome.reply.exit_code, 126);
            let text = stderr(&ran);
            assert!(
                text.starts_with("winter: cannot install: ") && text.contains("cwd-cause"),
                "{text}"
            );
        }
    }

    #[test]
    fn install_route_refuses_an_invalid_override_before_either_adapter() {
        let mut scenario = Scenario::default();
        scenario.env.push((
            "WINTER_HUB_RELEASE_REPO".into(),
            "https://u:p@host/r".into(),
        ));
        let ran = scenario.run(&["install", "hub", "2.0.0"]);
        assert_eq!(ran.events, ["environment"]);
        assert_eq!(
            ran.outcome.reply,
            reply(
                "hub 2.0.0 failed\n",
                "winter: cannot install hub 2.0.0: WINTER_HUB_RELEASE_REPO must be owner/repo\n",
                1
            )
        );
    }

    #[test]
    fn install_route_hands_over_only_the_named_roles_fork_and_cache_home() {
        let forks = || {
            let mut scenario = Scenario::default();
            scenario.env.extend(entries(&[
                ("WINTER_WORKSPACE_RELEASE_REPO", "a/workspace"),
                ("WINTER_HUB_RELEASE_REPO", "a/hub"),
                ("WINTER_RUNNER_RELEASE_REPO", "a/runner"),
            ]));
            scenario
        };
        for (role, name) in [
            ("workspace", "Workspace"),
            ("hub", "Hub"),
            ("runner", "Runner"),
        ] {
            let ran = forks().run(&["install", role, "2.0.0"]);
            let home = format!("/cache/winter/rehearsals/a/{role}");
            assert_eq!(
                ran.events,
                [
                    "environment".to_owned(),
                    format!("releases {name} a/{role}"),
                    format!("cache {name} 2.0.0 in {home}"),
                ]
            );
            assert_eq!(
                ran.outcome.reply,
                reply(
                    &format!("{role} 2.0.0 already-present\n"),
                    &format!("winter: {role} rehearsal from a/{role}; XDG_CACHE_HOME={home}\n"),
                    0
                )
            );
        }

        let ran = forks().run(&["install"]);
        assert_eq!(count(&ran, "releases"), 1);
        assert_eq!(count(&ran, "cache Hub 1.0.0 in /cache"), 1);
        assert!(ran.outcome.reply.stderr.is_empty());

        let mut other = Scenario::default();
        other
            .env
            .push(("WINTER_RUNNER_RELEASE_REPO".into(), "a/runner".into()));
        let ran = other.run(&["install", "hub", "2.0.0"]);
        assert_eq!(
            ran.events,
            ["environment", "releases", "cache Hub 2.0.0 in /cache"]
        );

        let mut unknown = Scenario::default();
        unknown
            .env
            .push(("WINTER_FLEET_RELEASE_REPO".into(), "a/fleet".into()));
        let ran = unknown.run(&["install", "fleet", "2.0.0"]);
        assert_eq!(ran.outcome.reply.exit_code, 2);
        assert!(ran.events.is_empty());
    }

    fn with(pairs: &[(&str, &str)]) -> Scenario {
        let mut scenario = Scenario::default();
        scenario.env.extend(entries(pairs));
        scenario
    }

    #[test]
    fn an_invalid_offline_setting_exits_2_before_any_other_capture() {
        for value in ["yes", "true", "2", "01", " 1"] {
            for args in [
                &["hub"][..],
                &["-v", "hub", "x"],
                &["install", "hub", "2.0.0"],
                &["install"],
            ] {
                let scenario = Scenario {
                    cwd: None,
                    env: entries(&[("WINTER_OFFLINE", value)]),
                    ..Scenario::default()
                };
                let ran = scenario.run(args);
                assert_eq!(ran.events, ["environment"], "{value:?} {args:?}");
                assert_eq!(
                    ran.outcome.reply,
                    reply("", "winter: invalid WINTER_OFFLINE; use 0 or 1\n", 2),
                    "{value:?} {args:?}"
                );
            }
        }
    }

    #[test]
    fn the_flag_overrides_any_setting_and_offline_never_builds_the_client() {
        for (flag, value) in [
            (true, None),
            (true, Some("0")),
            (true, Some("not-a-setting")),
            (false, Some("1")),
        ] {
            let mut pairs = vec![];
            pairs.extend(value.map(|value| ("WINTER_OFFLINE", value)));
            let run = |args: &[&str]| {
                let mut spelled: Vec<&str> = flag.then_some("--offline").into_iter().collect();
                spelled.extend(args);
                with(&pairs).run(&spelled)
            };
            let case = (flag, value);

            let ran = run(&["install", "hub", "2.0.0"]);
            assert_eq!(
                ran.events,
                ["environment", "cache Hub 2.0.0 in /cache"],
                "{case:?}"
            );
            assert_eq!(
                ran.outcome.reply,
                reply("hub 2.0.0 already-present\n", "", 0)
            );

            let ran = run(&["install", "hub", ABSENT]);
            assert_eq!(
                ran.events,
                ["environment", "cache Hub 3.0.0 in /cache"],
                "{case:?}"
            );
            assert_eq!(
                ran.outcome.reply,
                reply(
                    "hub 3.0.0 failed\n",
                    "winter: cannot install hub 3.0.0: v3.0.0 is not cached and release access \
                     is offline\nwinter: run `winter install hub 3.0.0` without --offline or \
                     WINTER_OFFLINE to fetch it\n",
                    1
                ),
                "{case:?}"
            );

            let ran = run(&["install"]);
            assert_eq!(count(&ran, "releases"), 0, "{case:?}");
            assert_eq!(count(&ran, "cache Hub 1.0.0 in /cache"), 1, "{case:?}");

            let ran = run(&["hub", "x"]);
            assert_eq!(ran.replaced.len(), 1, "{case:?}");
            assert_eq!(ran.replaced[0].args, ["x"], "{case:?}");
            assert_eq!(count(&ran, "releases"), 0, "{case:?}");
        }
    }

    #[test]
    fn unset_empty_and_zero_settings_stay_online() {
        for value in [None, Some(""), Some("0")] {
            let pairs: Vec<_> = value
                .map(|value| ("WINTER_OFFLINE", value))
                .into_iter()
                .collect();
            let ran = with(&pairs).run(&["install", "hub", "2.0.0"]);
            assert_eq!(
                ran.events,
                ["environment", "releases", "cache Hub 2.0.0 in /cache"],
                "{value:?}"
            );
        }
    }

    #[test]
    fn an_offline_named_install_needs_no_working_directory() {
        let scenario = Scenario {
            cwd: None,
            ..Scenario::default()
        };
        let ran = scenario.run(&["--offline", "install", "hub", "2.0.0"]);
        assert_eq!(ran.events, ["environment", "cache Hub 2.0.0 in /cache"]);
        assert_eq!(ran.outcome.reply.exit_code, 0);

        for args in [
            &["--offline", "install", "hub", "2.0.0"][..],
            &["--offline", "hub"],
        ] {
            let scenario = Scenario {
                env: vec![],
                ..Scenario::default()
            };
            let ran = scenario.run(args);
            assert_eq!(ran.outcome.reply.exit_code, 126, "{args:?}");
            assert!(ran.events.iter().all(|event| !event.starts_with("cache")));
        }
    }

    #[test]
    fn an_offline_unpinned_install_uses_a_selection_and_discovers_nothing() {
        let ran = Scenario::default().run(&["--offline", "install", "hub"]);
        assert_eq!(count(&ran, "releases"), 0);
        assert_eq!(count(&ran, "cache Hub 1.0.0 in /cache"), 1);
        assert_eq!(ran.outcome.reply.exit_code, 0);

        for (args, role) in [
            (&["--offline", "install", "hub", "latest"][..], "hub"),
            (&["--offline", "install", "runner"], "runner"),
        ] {
            let ran = Scenario::default().run(args);
            assert_eq!(count(&ran, "releases"), 0, "{args:?}");
            assert!(ran.events.iter().all(|event| !event.starts_with("cache")));
            assert_eq!(
                ran.outcome.reply.stdout,
                format!("{role} - failed\n").into_bytes(),
                "{args:?}"
            );
            assert_eq!(ran.outcome.reply.exit_code, 1, "{args:?}");
        }
    }

    #[test]
    fn an_offline_install_keeps_the_override_binding_and_cache_home() {
        let secret = "https://user:secret@host/r";
        let ran = with(&[("WINTER_HUB_RELEASE_REPO", secret)]).run(&[
            "--offline",
            "install",
            "hub",
            "2.0.0",
        ]);
        assert_eq!(ran.events, ["environment"]);
        assert_eq!(ran.outcome.reply.exit_code, 1);
        assert!(!stderr(&ran).contains("secret"), "{}", stderr(&ran));

        let ran = with(&[("WINTER_HUB_RELEASE_REPO", "a/hub")]).run(&[
            "--offline",
            "install",
            "hub",
            ABSENT,
        ]);
        let home = "/cache/winter/rehearsals/a/hub";
        assert_eq!(
            ran.events,
            [
                "environment".to_owned(),
                format!("cache Hub 3.0.0 in {home}")
            ]
        );
        assert_eq!(
            stderr(&ran),
            format!(
                "winter: hub rehearsal from a/hub; XDG_CACHE_HOME={home}\n\
                 winter: cannot install hub 3.0.0: v3.0.0 is not cached and release access is \
                 offline\nwinter: run `winter install hub 3.0.0` without --offline or \
                 WINTER_OFFLINE to fetch it\n"
            )
        );

        // Bare install reads no override value, and only the key's presence unsets it.
        for value in ["", secret] {
            let ran = with(&[("WINTER_HUB_RELEASE_REPO", value)]).run(&["--offline", "install"]);
            assert_eq!(count(&ran, "cache Hub 1.0.0 in /cache"), 1, "{value:?}");
            assert_eq!(ran.outcome.reply.exit_code, 0, "{value:?}");
        }
    }

    #[test]
    fn an_offline_uncached_dispatch_keeps_its_directory_and_names_the_online_install() {
        for (args, pairs) in [
            (&["--offline", "hub"][..], &[][..]),
            (&["hub"], &[("WINTER_OFFLINE", "1")]),
        ] {
            let mut scenario = with(pairs);
            scenario
                .env
                .push(("XDG_CACHE_HOME".into(), "/empty".into()));
            scenario
                .env
                .retain(|(key, value)| key != "XDG_CACHE_HOME" || value == "/empty");
            scenario
                .env
                .push(("WINTER_HUB_RELEASE_REPO".into(), "".into()));
            let ran = scenario.run(args);
            assert_eq!(ran.outcome.reply.exit_code, 127, "{args:?}");
            assert_eq!(
                stderr(&ran),
                format!(
                    "winter: cannot run hub: version 1.0.0 (from /work/.winterrc) is not cached; \
                     expected {}\nwinter: run `env -u WINTER_HUB_RELEASE_REPO winter install hub \
                     1.0.0` without --offline or WINTER_OFFLINE to fetch it\n",
                    release("/empty").display()
                ),
                "{args:?}"
            );
            assert_eq!(count(&ran, "releases"), 0);
        }
    }

    #[test]
    fn legacy_ignores_the_setting_and_loses_only_the_leading_flag() {
        let scenario = with(&[("WINTER_OFFLINE", "not-a-setting")]);
        let inherited = scenario.env.clone();
        let ran = scenario.run(&["--offline", "-v", "ws", "--offline"]);
        let [(request, env)] = &ran.setup[..] else {
            panic!("expected one setup: {:?}", ran.events);
        };
        assert_eq!(request.args, ["-v", "ws", "--offline"]);
        assert_eq!(env.inherited, inherited);
        assert_eq!(count(&ran, "releases"), 0);
    }

    #[cfg(feature = "dev-sample")]
    #[test]
    fn the_sample_ignores_the_setting_and_loses_only_the_leading_flag() {
        let scenario = Scenario {
            env: entries(&[
                ("WINTER_DEV_SAMPLE_PATH", "/opt/sample"),
                ("WINTER_OFFLINE", "not-a-setting"),
            ]),
            ..Scenario::default()
        };
        let ran = scenario.run(&["--offline", "sample", "--offline"]);
        assert_eq!(ran.events, ["environment", "replace"]);
        assert_eq!(ran.replaced[0].args, ["--offline"]);
        assert!(
            ran.replaced[0]
                .env
                .iter()
                .any(|(key, value)| key == "WINTER_OFFLINE" && value == "not-a-setting")
        );
    }

    /// The replacement the recorder saw, its only one.
    fn replaced_once(ran: &Ran) -> &ExecRequest {
        let [exec] = &ran.replaced[..] else {
            panic!("expected one replacement: {:?}", ran.events);
        };
        exec
    }

    #[test]
    fn run_hands_the_exact_release_its_tail_and_reads_no_selection() {
        let mut scenario = Scenario::default();
        scenario
            .env
            .push(("WINTER_HUB_RELEASE_REPO".into(), "not a repository".into()));
        let inherited = scenario.env.clone();

        let ran = scenario.run(&["run", "hub", "1.0.0", "--", "--", "--help", "--offline", ""]);

        assert_eq!(count(&ran, "cwd"), 1);
        assert_eq!(count(&ran, "environment"), 1);
        assert!(
            ran.events.iter().all(|event| !event.starts_with("read ")),
            "{:?}",
            ran.events
        );
        // Online: the official source is built, never a fork's, and a hit fetches nothing.
        assert_eq!(count(&ran, "releases"), 1);
        assert!(!ran.events.iter().any(|event| event.starts_with("cache ")));
        assert_eq!(
            ran.events
                .iter()
                .filter(|event| !matches!(event.as_str(), "cwd" | "environment" | "releases"))
                .collect::<Vec<_>>(),
            [
                "inspect /cache Hub 1.0.0",
                "hold /cache",
                "replace",
                "unhold"
            ]
        );
        let exec = replaced_once(&ran);
        assert_eq!(exec.executable, release("/cache").join("winter-hub"));
        assert_eq!(exec.args, ["--", "--help", "--offline", ""]);
        let mut expected = inherited;
        expected.push(("WINTER_INVOKED_AS".into(), "winter hub".into()));
        assert_eq!(exec.env, expected);
        // The recorder fails as a missing file does, which is not retried.
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(ran.outcome.reply.stdout.is_empty());
        assert!(
            stderr(&ran).starts_with("winter: cannot run hub 1.0.0 (from command line): "),
            "{}",
            stderr(&ran)
        );
        assert!(ran.diagnostics.is_empty());
    }

    #[test]
    fn an_offline_run_builds_no_client_and_a_miss_exits_127() {
        let ran = Scenario::default().run(&["--offline", "run", "hub", "1.0.0", "--"]);
        assert_eq!(count(&ran, "releases"), 0);
        assert_eq!(replaced_once(&ran).args, Vec::<OsString>::new());

        let ran = with(&[("WINTER_OFFLINE", "1")]).run(&["run", "hub", "2.0.0", "--"]);
        assert_eq!(count(&ran, "releases"), 0);
        assert!(ran.replaced.is_empty());
        assert!(!ran.events.iter().any(|event| event.starts_with("cache ")));
        assert_eq!(ran.outcome.reply.exit_code, 127);
        assert_eq!(
            stderr(&ran),
            format!(
                "winter: cannot run hub: version 2.0.0 (from command line) is not cached; \
                 expected {}\nwinter: run `winter install hub 2.0.0` without --offline or \
                 WINTER_OFFLINE to fetch it\n",
                Path::new("/cache/winter/versions/hub/2.0.0")
                    .join(TARGET)
                    .display()
            )
        );
    }

    #[test]
    fn a_failed_acquisition_replaces_nothing() {
        let ran = Scenario::default().run(&["run", "hub", ABSENT, "--"]);
        assert!(ran.replaced.is_empty());
        assert_eq!(count(&ran, "cache Hub 3.0.0 in /cache"), 1);
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(
            stderr(&ran).starts_with("winter: cannot run hub 3.0.0 (from command line): "),
            "{}",
            stderr(&ran)
        );
    }

    const WARNING: &str = "winter: warning: installed hub 1.0.0 but could not sync the cache \
                           directory: sync-cause\n";

    #[test]
    fn a_fetch_warning_is_written_once_before_the_replacement_with_no_install_row() {
        let scenario = Scenario {
            fetched: true,
            ..Scenario::default()
        };
        let ran = scenario.run(&["-v", "run", "hub", "1.0.0", "--"]);
        assert_eq!(count(&ran, "cache Hub 1.0.0 in /cache"), 1);
        replaced_once(&ran);
        let verbose = format!(
            "winter: executing {}\n",
            release("/cache").join("winter-hub").display()
        );
        assert_eq!(ran.diagnostics, format!("{WARNING}{verbose}"));
        assert!(ran.outcome.reply.stdout.is_empty());
        assert!(!stderr(&ran).contains("warning"), "{}", stderr(&ran));
    }

    #[test]
    fn an_unwritable_fetch_warning_stops_the_handoff() {
        let scenario = Scenario {
            fetched: true,
            unwritable: true,
            ..Scenario::default()
        };
        let ran = scenario.run(&["run", "hub", "1.0.0", "--"]);
        assert!(ran.replaced.is_empty());
        assert_eq!(ran.outcome.reply, unwritten());
        assert_eq!(count(&ran, "unhold"), 1);
    }

    /// Hub has no selection from `/elsewhere`, and its latest stable release is cached 1.0.0.
    fn unselected() -> Scenario {
        Scenario {
            cwd: Some("/elsewhere"),
            latest_cached: true,
            ..Scenario::default()
        }
    }

    const SAVED: &str = "winter: saved hub 1.0.0 as your default\n";

    /// The events after the inputs were captured and the release client built.
    fn effects(ran: &Ran) -> Vec<&str> {
        ran.events
            .iter()
            .map(String::as_str)
            .filter(|event| {
                !matches!(*event, "cwd" | "environment" | "releases") && !event.starts_with("read ")
            })
            .collect()
    }

    #[test]
    fn a_selected_hit_reads_no_catalog_fetches_nothing_and_locks_no_default() {
        let ran = Scenario::default().run(&["hub"]);
        assert_eq!(
            effects(&ran),
            [
                "inspect /cache Hub 1.0.0",
                "hold /cache",
                "replace",
                "unhold"
            ]
        );
        assert!(ran.diagnostics.is_empty());
    }

    #[test]
    fn a_first_run_saves_the_latest_stable_release_before_the_replacement() {
        let ran = unselected().run(&["hub", "--flag"]);
        assert_eq!(
            effects(&ran),
            [
                "catalog Hub",
                "inspect /cache Hub 1.0.0",
                "hold /cache",
                "lock /config",
                "store Hub - 1.0.0",
                "replace",
                "unhold"
            ]
        );
        assert_eq!(ran.diagnostics, SAVED);
        assert_eq!(replaced_once(&ran).args, ["--flag"]);
        // A failed replacement exits 126 and leaves the saved default alone: one store, ever.
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert!(
            stderr(&ran).starts_with(
                "winter: cannot run hub 1.0.0 (from /config/winter/config.toml): cannot replace"
            ),
            "{}",
            stderr(&ran)
        );
        assert!(!stderr(&ran).contains("saved"), "{}", stderr(&ran));
    }

    #[test]
    fn a_first_run_that_loses_launches_the_winner_without_a_save_notice() {
        let scenario = Scenario {
            store: Store::Won,
            ..unselected()
        };
        let ran = scenario.run(&["hub"]);
        assert_eq!(count(&ran, "store Hub - 1.0.0"), 0);
        assert_eq!(
            effects(&ran)[effects(&ran).len() - 6..],
            [
                "lock /config",
                "unhold",
                "inspect /cache Hub 1.0.0",
                "hold /cache",
                "replace",
                "unhold"
            ]
        );
        assert!(ran.diagnostics.is_empty());
        assert!(!stderr(&ran).contains("saved"), "{}", stderr(&ran));
        replaced_once(&ran);
    }

    #[test]
    fn a_fetch_warning_precedes_the_save_notice_and_its_durability() {
        let scenario = Scenario {
            fetched: true,
            store: Store::Unsynced,
            ..unselected()
        };
        let ran = scenario.run(&["hub"]);
        assert_eq!(
            ran.diagnostics,
            format!(
                "{WARNING}{SAVED}winter: /config/winter changed but durability is uncertain: \
                 durability-cause\n"
            )
        );
        replaced_once(&ran);
    }

    #[test]
    fn a_failed_save_replaces_nothing_and_follows_the_fetch_warning() {
        let scenario = Scenario {
            fetched: true,
            store: Store::Fails,
            ..unselected()
        };
        let ran = scenario.run(&["hub"]);
        assert!(ran.replaced.is_empty());
        assert!(ran.diagnostics.is_empty());
        assert_eq!(ran.outcome.reply.exit_code, 126);
        assert_eq!(
            stderr(&ran),
            format!(
                "{WARNING}winter: cannot run hub 1.0.0: cannot save it as your default: defaults \
                 I/O at /config/winter/config.toml: save-cause\n"
            )
        );
        assert_eq!(count(&ran, "unhold"), 1);
    }

    #[test]
    fn an_unwritable_save_notice_exits_1_before_the_replacement_and_keeps_the_default() {
        let scenario = Scenario {
            unwritable: true,
            ..unselected()
        };
        let ran = scenario.run(&["hub"]);
        assert!(ran.replaced.is_empty());
        assert_eq!(ran.outcome.reply, unwritten());
        assert_eq!(count(&ran, "store Hub - 1.0.0"), 1);
        assert_eq!(count(&ran, "unhold"), 1);
    }

    #[test]
    fn an_offline_unselected_dispatch_names_use_and_neither_looks_up_nor_saves() {
        for (args, pairs) in [
            (&["--offline", "hub"][..], &[][..]),
            (&["hub"], &[("WINTER_OFFLINE", "1")]),
        ] {
            let mut scenario = unselected();
            scenario.env.extend(entries(pairs));
            let ran = scenario.run(args);
            assert_eq!(ran.outcome.reply.exit_code, 127, "{args:?}");
            assert_eq!(count(&ran, "releases"), 0);
            assert!(effects(&ran).is_empty(), "{:?}", ran.events);
            let text = stderr(&ran);
            assert!(text.starts_with("winter: cannot run hub: no version is selected"));
            assert!(
                text.ends_with(
                    "winter: select an installed version with `winter use hub <version>`\n"
                ),
                "{text}"
            );
        }
    }

    #[test]
    fn launch_time_is_epoch_seconds_with_a_fraction() {
        let at = |secs, nanos| launch_time(UNIX_EPOCH + Duration::new(secs, nanos)).unwrap();
        assert_eq!(at(1_700_000_000, 0), "1700000000.000000000");
        assert_eq!(at(7, 999_999_999), "7.999999999");
    }
}
