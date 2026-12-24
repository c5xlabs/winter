use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::convert::Infallible;
use std::ffi::OsString;
use std::fs;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use winter_platform::{
    CliIdentity, ConfigFiles, Control, DispatchEnv, DispatchError, DispatchRequest, ExecRequest,
    LegacyRequest, Process, Reply, Request, Role, Route, Selection, SelectionSource, classify,
    control_reply, resolve, usage_reply,
};

#[path = "component/cache_view.rs"]
mod cache_view;
#[path = "component/current.rs"]
mod current;
#[path = "component/first_launch.rs"]
mod first_launch;
#[path = "component/list.rs"]
mod list;
#[path = "component/one_off.rs"]
mod one_off;
#[path = "component/release_source.rs"]
mod release_source;
#[path = "component/retirement.rs"]
mod retirement;
#[path = "component/update_defaults.rs"]
mod update_defaults;
#[path = "component/use_default.rs"]
mod use_default;
#[path = "component/versions.rs"]
mod versions;
#[path = "component/which.rs"]
mod which;

const ID: CliIdentity = CliIdentity {
    version: "7.6.5-component",
};

fn argv(args: &[&str]) -> Vec<OsString> {
    std::iter::once("not-winter")
        .chain(args.iter().copied())
        .map(Into::into)
        .collect()
}

/// The request of a command line the platform answers itself.
fn foundation(args: Vec<OsString>) -> Result<Request, winter_platform::UsageError> {
    match classify(args, &ID)?.route {
        Route::Foundation(request) => Ok(request),
        other => panic!("expected a foundation route, got {other:?}"),
    }
}

fn reply(args: Vec<OsString>) -> Reply {
    match foundation(args) {
        Ok(Request::Control(control)) => control_reply(control, ID),
        Ok(Request::Install(_)) => panic!("unexpected install request"),
        Ok(Request::Manage(_)) => panic!("unexpected management request"),
        Ok(Request::Run(_)) => panic!("unexpected run request"),
        #[cfg(feature = "dev-sample")]
        Ok(Request::Sample(_)) => panic!("unexpected sample request"),
        Err(error) => usage_reply(error),
    }
}

#[test]
fn facade_help_and_identity() {
    let bare = reply(argv(&[]));
    for flag in ["-h", "--help", "help"] {
        assert_eq!(reply(argv(&[flag])), bare);
    }
    assert_eq!(bare.exit_code, 0);
    assert!(
        bare.stderr.is_empty() && bare.stdout.ends_with(b"\n") && !bare.stdout.ends_with(b"\n\n")
    );
    let text = String::from_utf8(bare.stdout.clone()).unwrap();
    assert!(text.contains("Usage: winter") && !text.contains('\x1b'));
    assert!(text.lines().all(|line| line.chars().count() <= 100));
    for advertised in [
        "\n  workspace  ",
        "\n  hub        ",
        "\n  runner     ",
        "\n  help       ",
        "\n  context    ",
        "-v, --verbose",
        "--offline",
        "WINTER_OFFLINE",
    ] {
        assert!(text.contains(advertised), "missing {advertised}: {text}");
    }
    for moved in ["enable-legacy-winter", "--winter=PATH", "winter init"] {
        assert!(!text.contains(moved), "unexpected {moved}: {text}");
    }
    assert_eq!(reply(vec![OsString::from_vec(vec![0xff])]), bare);
    for flag in ["-V", "--version"] {
        assert_eq!(
            foundation(argv(&[flag])).unwrap(),
            Request::Control(Control::Version)
        );
        let version = reply(argv(&[flag]));
        assert_eq!(version.stdout, b"winter 7.6.5-component\n");
        assert!(version.stderr.is_empty() && version.exit_code == 0);
    }
}

#[test]
fn facade_unsupported_raw_input() {
    let mut cases = vec![argv(&["--bogus"]), argv(&["unknown"])];
    #[cfg(not(feature = "dev-sample"))]
    cases.push(argv(&["sample", "--help"]));
    cases.push(vec!["winter".into(), OsString::from_vec(vec![0xff, 0xfe])]);
    for args in cases {
        let result = reply(args);
        assert_eq!(result.exit_code, 2);
        assert!(result.stdout.is_empty());
        let text = String::from_utf8_lossy(&result.stderr);
        assert!(text.contains("--help") && !text.contains('\x1b'), "{text}");
    }
}

#[test]
fn facade_classification_routes_native_tokens() {
    let route = |args: &[&str]| classify(argv(args), &ID).map(|c| c.route);
    let owned = |args: &[&str]| args.iter().map(OsString::from).collect::<Vec<_>>();
    assert_eq!(
        route(&["runner", "--help"]).unwrap(),
        Route::Modern(DispatchRequest {
            role: Role::Runner,
            args: owned(&["--help"]),
        })
    );
    assert_eq!(
        route(&["--winter=src", "-v", "init"]).unwrap(),
        Route::Legacy(LegacyRequest {
            args: owned(&["-v", "init"]),
            source_override: Some(PathBuf::from("src")),
            init_index: Some(1),
        })
    );
    assert_eq!(
        route(&["--version"]).unwrap(),
        Route::Foundation(Request::Control(Control::Version))
    );
    let error = usage_reply(route(&["--winter=src", "hub"]).unwrap_err());
    assert_eq!(error.exit_code, 2);
    assert!(error.stdout.is_empty() && !error.stderr.is_empty());
}

/// Records the request and fails like the OS does: by default for an unrunnable file
/// (`ENOEXEC`).
#[derive(Default)]
struct RecordingProcess {
    errno: Option<i32>,
    seen: Vec<ExecRequest>,
}

impl Process for RecordingProcess {
    fn replace(&mut self, request: ExecRequest) -> io::Result<Infallible> {
        self.seen.push(request);
        Err(io::Error::from_raw_os_error(
            self.errno.unwrap_or(libc::ENOEXEC),
        ))
    }
}

#[test]
fn facade_process_port_takes_ownership_of_the_request() {
    let native = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
    let (mut reader, writer) = io::pipe().unwrap();
    let writer = OwnedFd::from(writer);
    let number = writer.as_raw_fd();
    let mut process = RecordingProcess::default();
    let port: &mut dyn Process = &mut process;

    port.replace(ExecRequest {
        executable: PathBuf::from(native(b"/opt/\xff")),
        args: vec![native(b"a\xfe")],
        cwd: Some(PathBuf::from(native(b"/work/\xfd"))),
        env: vec![(native(b"K\xfc"), native(b"\xfb"))],
        inherited_fds: vec![writer],
    })
    .unwrap_err();

    let [seen] = &process.seen[..] else {
        panic!("expected one request");
    };
    assert_eq!(seen.executable.as_os_str(), native(b"/opt/\xff"));
    assert_eq!(seen.args, [native(b"a\xfe")]);
    assert_eq!(seen.cwd, Some(PathBuf::from(native(b"/work/\xfd"))));
    assert_eq!(seen.env, [(native(b"K\xfc"), native(b"\xfb"))]);
    assert_eq!(seen.inherited_fds.len(), 1);
    assert_eq!(seen.inherited_fds[0].as_raw_fd(), number);
    // The double now holds the only write end: dropping it ends the stream.
    drop(process);
    assert_eq!(reader.read(&mut [0]).unwrap(), 0);
}

/// A virtual tree from `/`: unlisted paths are not found, and every read is recorded.
#[derive(Default)]
struct MemoryFiles {
    files: HashMap<PathBuf, Result<Vec<u8>, io::ErrorKind>>,
    reads: RefCell<Vec<PathBuf>>,
}

impl MemoryFiles {
    fn with(mut self, path: &str, content: impl AsRef<[u8]>) -> Self {
        self.files
            .insert(path.into(), Ok(content.as_ref().to_vec()));
        self
    }

    fn failing(mut self, path: &str, kind: io::ErrorKind) -> Self {
        self.files.insert(path.into(), Err(kind));
        self
    }

    fn reads(&self) -> Vec<PathBuf> {
        self.reads.borrow().clone()
    }
}

impl ConfigFiles for MemoryFiles {
    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        self.reads.borrow_mut().push(path.to_owned());
        match self.files.get(path) {
            Some(Ok(content)) => Ok(content.clone()),
            Some(Err(kind)) => Err(io::Error::new(*kind, "injected failure")),
            None => Err(io::ErrorKind::NotFound.into()),
        }
    }
}

/// Both lock-taking and spawning tests need exclusive access: even a lock-taking test can
/// spawn while writing a script fixture, whose executable probe inherits concurrent locks.
static GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn locking() -> std::sync::MutexGuard<'static, ()> {
    GATE.lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn spawning() -> std::sync::MutexGuard<'static, ()> {
    locking()
}

#[cfg(test)]
fn try_locking() -> bool {
    GATE.try_lock().is_ok()
}

#[test]
fn lock_taking_tests_exclude_other_lock_taking_tests() {
    let _gate = locking();
    assert!(!try_locking(), "another lock-taking test can enter");
}

/// Every entry under `dir`, with the content of each file and the target of each link.
fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
    let mut entries = BTreeMap::new();
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let kind = fs::symlink_metadata(&path).unwrap().file_type();
        if kind.is_symlink() {
            let target = fs::read_link(&path).unwrap();
            entries.insert(path, Some(target.into_os_string().into_vec()));
        } else if kind.is_dir() {
            entries.extend(snapshot(&path));
            entries.insert(path, None);
        } else {
            let content = fs::read(&path).unwrap();
            entries.insert(path, Some(content));
        }
    }
    entries
}

mod selection {
    use super::*;
    use winter_platform::ViewFiles;

    const ROLES: [Role; 3] = [Role::Workspace, Role::Hub, Role::Runner];
    const CWD: &str = "/srv/deployment/app";
    const USER: &str = "/xdg/winter/config.toml";

    #[test]
    fn observation_shares_reads_and_keeps_independent_defaults() {
        let files = MemoryFiles::default()
            .with(PINS[0], one("workspace", "4.0.0"))
            .with(RCS[0], all("1.0.0"))
            .with(RCS[3], all("2.0.0"))
            .with(USER, all("3.0.0"));
        let view = ViewFiles::new(&files);
        for role in ROLES {
            let result = view.role(role, &env(CWD));
            let effective = result.effective.unwrap().unwrap();
            assert_eq!(
                effective.version.as_str(),
                if role == Role::Workspace {
                    "4.0.0"
                } else {
                    "2.0.0"
                }
            );
            assert_eq!(
                effective.source,
                if role == Role::Workspace {
                    pin(PINS[0])
                } else {
                    directory(RCS[3])
                }
            );
            assert_eq!(result.default.unwrap().unwrap().as_str(), "3.0.0");
        }
        let reads = files.reads();
        for path in &reads {
            assert_eq!(reads.iter().filter(|other| *other == path).count(), 1);
        }
        assert!(reads.contains(&PathBuf::from(RCS[1])));
    }

    #[test]
    fn observation_seeds_user_and_new_view_reads_changes() {
        struct Changing(RefCell<usize>);
        impl ConfigFiles for Changing {
            fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
                if path != Path::new(USER) {
                    return Err(io::ErrorKind::NotFound.into());
                }
                let mut count = self.0.borrow_mut();
                *count += 1;
                Ok(all(if *count == 1 { "1.0.0" } else { "2.0.0" }).into_bytes())
            }
        }
        let files = Changing(RefCell::new(0));
        let seeded =
            ViewFiles::with_user_file(&files, Path::new("/xdg"), Some(all("9.0.0").into_bytes()));
        assert_eq!(
            seeded
                .role(Role::Hub, &env(CWD))
                .default
                .unwrap()
                .unwrap()
                .as_str(),
            "9.0.0"
        );
        assert_eq!(*files.0.borrow(), 0);
        let first = ViewFiles::new(&files);
        assert_eq!(
            first
                .role(Role::Hub, &env(CWD))
                .default
                .unwrap()
                .unwrap()
                .as_str(),
            "1.0.0"
        );
        assert_eq!(
            first
                .role(Role::Runner, &env(CWD))
                .default
                .unwrap()
                .unwrap()
                .as_str(),
            "1.0.0"
        );
        let next = ViewFiles::new(&files);
        assert_eq!(
            next.role(Role::Hub, &env(CWD))
                .default
                .unwrap()
                .unwrap()
                .as_str(),
            "2.0.0"
        );
    }

    #[test]
    fn observation_retains_errors_and_effective_short_circuit() {
        let files = MemoryFiles::default()
            .with(PINS[0], one("workspace", "4.0.0"))
            .with(USER, "bad [");
        let view = ViewFiles::new(&files);
        assert!(
            view.effective(Role::Workspace, &env(CWD))
                .unwrap()
                .is_some()
        );
        assert!(!files.reads().contains(&USER.into()));
        let result = view.role(Role::Workspace, &env(CWD));
        assert!(result.effective.unwrap().is_some());
        assert!(
            matches!(result.default, Err(DispatchError::InvalidConfig { file, .. }) if file == Path::new(USER))
        );
        let files = MemoryFiles::default().failing(RCS[0], io::ErrorKind::PermissionDenied);
        let view = ViewFiles::new(&files);
        for role in ROLES {
            assert!(
                matches!(view.role(role, &env(CWD)).effective, Err(DispatchError::InvalidConfig { file, .. }) if file == Path::new(RCS[0]))
            );
        }
        assert_eq!(
            files
                .reads()
                .iter()
                .filter(|path| *path == Path::new(RCS[0]))
                .count(),
            1
        );
        let empty = MemoryFiles::default();
        let view = ViewFiles::new(&empty);
        for role in ROLES {
            let result = view.role(role, &env(CWD));
            assert!(result.effective.unwrap().is_none());
            assert!(result.default.unwrap().is_none());
        }
    }

    fn env(cwd: &str) -> DispatchEnv {
        DispatchEnv {
            cwd: cwd.into(),
            config_home: "/xdg".into(),
            cache_home: "/cache".into(),
            target: "test-target",
            inherited: vec![],
        }
    }

    fn all(version: &str) -> String {
        format!(
            "[versions]\nworkspace = \"{version}\"\nhub = \"{version}\"\nrunner = \"{version}\"\n"
        )
    }

    fn one(role: &str, version: &str) -> String {
        format!("[versions]\n{role} = \"{version}\"\n")
    }

    fn selected(role: Role, cwd: &str, files: &MemoryFiles) -> Selection {
        let selection = resolve(role, &env(cwd), files).unwrap();
        assert_eq!(selection.role, role);
        selection
    }

    fn assert_selects(role: Role, files: &MemoryFiles, version: &str, source: SelectionSource) {
        let selection = selected(role, CWD, files);
        assert_eq!(selection.version.as_str(), version, "{role:?}");
        assert_eq!(selection.source, source, "{role:?}");
    }

    fn directory(file: &str) -> SelectionSource {
        SelectionSource::Directory { file: file.into() }
    }

    fn pin(file: &str) -> SelectionSource {
        SelectionSource::Pin { file: file.into() }
    }

    fn user_default() -> SelectionSource {
        SelectionSource::UserDefault { file: USER.into() }
    }

    fn invalid(role: Role, files: &MemoryFiles) -> (PathBuf, String) {
        match resolve(role, &env(CWD), files) {
            Err(DispatchError::InvalidConfig {
                role: requested,
                file,
                reason,
            }) => {
                assert_eq!(requested, role);
                (file, reason)
            }
            other => panic!("expected invalid configuration for {role:?}, got {other:?}"),
        }
    }

    fn paths(paths: &[&str]) -> Vec<PathBuf> {
        paths.iter().map(PathBuf::from).collect()
    }

    const PINS: [&str; 4] = [
        "/srv/deployment/app/.winter/config.toml",
        "/srv/deployment/.winter/config.toml",
        "/srv/.winter/config.toml",
        "/.winter/config.toml",
    ];
    const RCS: [&str; 4] = [
        "/.winterrc",
        "/srv/.winterrc",
        "/srv/deployment/.winterrc",
        "/srv/deployment/app/.winterrc",
    ];

    #[test]
    fn each_role_inherits_and_overrides_independently_with_its_winning_source() {
        let files = MemoryFiles::default()
            .with(RCS[0], all("1.0.0"))
            .with(RCS[1], one("hub", "2.0.0"))
            .with(RCS[2], "[versions]\n")
            .with(RCS[3], one("runner", "3.0.0"));
        assert_selects(Role::Workspace, &files, "1.0.0", directory(RCS[0]));
        assert_selects(Role::Hub, &files, "2.0.0", directory(RCS[1]));
        assert_selects(Role::Runner, &files, "3.0.0", directory(RCS[3]));
        // A child below the cwd's ancestors never participates.
        let above = selected(Role::Runner, "/srv/deployment", &files);
        assert_eq!(above.version.as_str(), "1.0.0");
    }

    #[test]
    fn home_participates_only_as_an_actual_ancestor() {
        for role in ROLES {
            let files = MemoryFiles::default()
                .with("/home/me/.winterrc", all("9.0.0"))
                .with(RCS[1], all("1.0.0"));
            assert_selects(role, &files, "1.0.0", directory(RCS[1]));
            assert!(!files.reads().iter().any(|path| path.starts_with("/home")));
            let below = selected(role, "/home/me/project", &files);
            assert_eq!(below.source, directory("/home/me/.winterrc"));
        }
    }

    #[test]
    fn nearest_workspace_pin_wins_without_reading_directory_or_user_files() {
        let files = MemoryFiles::default()
            .with(PINS[1], one("workspace", "4.0.0"))
            .with(PINS[2], one("workspace", "5.0.0"))
            .with(RCS[3], all("1.0.0"))
            .with(USER, all("8.0.0"));
        assert_selects(Role::Workspace, &files, "4.0.0", pin(PINS[1]));
        assert_eq!(files.reads(), paths(&PINS[..2]));
    }

    #[test]
    fn absent_pin_falls_through_without_consulting_an_outer_workspace() {
        for nearest in [
            "",
            "[versions]\nhub = \"not a version\"\nrunner = 7\n",
            "enable-legacy-winter = true\n",
        ] {
            let files = MemoryFiles::default()
                .with(PINS[1], nearest)
                .with(PINS[2], one("workspace", "5.0.0"))
                .with(RCS[1], one("workspace", "1.0.0"));
            assert_selects(Role::Workspace, &files, "1.0.0", directory(RCS[1]));
            let mut expected = paths(&PINS[..2]);
            expected.extend(paths(&RCS));
            assert_eq!(files.reads(), expected);
        }
    }

    #[test]
    fn hub_and_runner_never_read_workspace_configuration() {
        for role in [Role::Hub, Role::Runner] {
            let mut files = MemoryFiles::default().with(USER, all("8.0.0"));
            for path in PINS {
                files = files.with(path, "not toml [");
            }
            assert_selects(role, &files, "8.0.0", user_default());
            let mut expected = paths(&RCS);
            expected.push(USER.into());
            assert_eq!(files.reads(), expected);
        }
    }

    #[test]
    fn user_defaults_are_independent_and_lose_to_directory_selections() {
        let user = "[versions]\nworkspace = \"1.3.0\"\nhub = \"1.8.0\"\nrunner = \"1.9.0\"\n";
        let files = MemoryFiles::default().with(USER, user);
        assert_selects(Role::Workspace, &files, "1.3.0", user_default());
        assert_selects(Role::Hub, &files, "1.8.0", user_default());
        assert_selects(Role::Runner, &files, "1.9.0", user_default());

        let files = files.with(RCS[1], one("hub", "2.0.0"));
        assert_selects(Role::Hub, &files, "2.0.0", directory(RCS[1]));
        assert_selects(Role::Runner, &files, "1.9.0", user_default());
    }

    #[test]
    fn user_file_is_not_read_when_a_directory_value_exists() {
        for role in ROLES {
            let files = MemoryFiles::default()
                .with(RCS[0], all("1.0.0"))
                .with(USER, "not toml [");
            assert_selects(role, &files, "1.0.0", directory(RCS[0]));
            assert!(!files.reads().contains(&PathBuf::from(USER)), "{role:?}");
        }
    }

    #[test]
    fn missing_selection_lists_every_consulted_path_in_order() {
        for user in [
            None,
            Some(""),
            Some("[versions]\n"),
            Some("[other]\nx = 1\n"),
        ] {
            for role in ROLES {
                let mut files = MemoryFiles::default();
                if let Some(user) = user {
                    files = files.with(USER, user);
                }
                let mut expected = Vec::new();
                if role == Role::Workspace {
                    expected = paths(&PINS);
                }
                expected.extend(paths(&RCS));
                expected.push(USER.into());
                match resolve(role, &env(CWD), &files) {
                    Err(DispatchError::NoSelection {
                        role: missing,
                        searched,
                    }) => {
                        assert_eq!(missing, role);
                        assert_eq!(searched, expected);
                        assert_eq!(files.reads(), expected);
                    }
                    other => panic!("expected no selection, got {other:?}"),
                }
            }
        }
        // Discovery stops at a pinless workspace config, so outer candidates are not listed.
        let files = MemoryFiles::default().with(PINS[0], "");
        let Err(DispatchError::NoSelection { searched, .. }) =
            resolve(Role::Workspace, &env(CWD), &files)
        else {
            panic!("expected no selection");
        };
        let mut expected = paths(&PINS[..1]);
        expected.extend(paths(&RCS));
        expected.push(USER.into());
        assert_eq!(searched, expected);
    }

    /// Contents no selection file may hold, with the text its reason must name.
    const BROKEN: [(&[u8], &str); 5] = [
        (b"[versions", "TOML"),
        (b"\xff", "utf-8"),
        (
            b"[versions]\nhub = \"1.0.0\"\nhub = \"1.0.0\"\n",
            "duplicate",
        ),
        (b"versions = \"1.0.0\"\n", "`versions` must be a table"),
        (b"[[versions]]\n", "`versions` must be a table"),
    ];

    #[test]
    fn broken_files_are_invalid_configuration_wherever_they_are_read() {
        for (content, cause) in BROKEN {
            for (role, file) in [
                (Role::Hub, RCS[1]),
                (Role::Runner, USER),
                (Role::Workspace, PINS[1]),
            ] {
                let files = MemoryFiles::default().with(file, content);
                let (found, reason) = invalid(role, &files);
                assert_eq!(found, PathBuf::from(file));
                assert!(reason.contains(cause), "{reason}");
            }
        }
    }

    #[test]
    fn every_recognized_value_is_validated_even_when_shadowed_or_for_another_role() {
        for (key, value, cause) in [
            ("workspace", "\"latest\"", "latest"),
            ("hub", "\"^1.0.0\"", "^1.0.0"),
            ("runner", "\"../1.0.0\"", "../1.0.0"),
            ("runner", "1", "must be a string"),
        ] {
            let content = format!("[versions]\n{key} = {value}\n");
            for file in [RCS[0], USER] {
                for role in ROLES {
                    let mut files = MemoryFiles::default().with(file, &content);
                    if file == RCS[0] {
                        // A child shadows every role.
                        files = files.with(RCS[3], all("1.0.0"));
                    }
                    let (found, reason) = invalid(role, &files);
                    assert_eq!(found, PathBuf::from(file));
                    assert!(reason.contains(&format!("`versions.{key}`")), "{reason}");
                    assert!(reason.contains(cause), "{reason}");
                }
            }
        }
    }

    #[test]
    fn invalid_pin_is_not_skipped() {
        for value in ["\"1.0\"", "true"] {
            let files = MemoryFiles::default()
                .with(PINS[0], format!("[versions]\nworkspace = {value}\n"))
                .with(RCS[0], all("1.0.0"));
            let (file, reason) = invalid(Role::Workspace, &files);
            assert_eq!(file, PathBuf::from(PINS[0]));
            assert!(reason.contains("`versions.workspace`"), "{reason}");
            assert_eq!(files.reads(), paths(&PINS[..1]));
        }
    }

    #[test]
    fn read_failures_other_than_not_found_are_not_skipped() {
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::IsADirectory,
            io::ErrorKind::NotADirectory,
        ] {
            for (role, file) in [
                (Role::Workspace, PINS[1]),
                (Role::Hub, RCS[0]),
                (Role::Runner, USER),
            ] {
                // Lower-precedence selections that a skip would reach.
                let mut files = MemoryFiles::default()
                    .with(RCS[2], one("workspace", "1.0.0"))
                    .with(RCS[3], one("hub", "1.0.0"));
                if file != USER {
                    files = files.with(USER, all("8.0.0"));
                }
                let files = files.failing(file, kind);
                let (found, reason) = invalid(role, &files);
                assert_eq!(found, PathBuf::from(file));
                assert!(reason.contains("injected failure"), "{reason}");
            }
        }
    }

    #[test]
    fn unknown_tables_and_keys_are_ignored() {
        let content = "top = 1\n[versions]\nhub = \"2.0.0\"\nworkspace = \"2.0.0\"\nfuture = 3\n\
                       [other]\nversions = \"latest\"\n";
        for (role, file, source) in [
            (Role::Hub, RCS[1], directory(RCS[1])),
            (Role::Hub, USER, user_default()),
            (Role::Workspace, PINS[1], pin(PINS[1])),
        ] {
            let files = MemoryFiles::default().with(file, content);
            assert_selects(role, &files, "2.0.0", source);
        }
    }
}

mod dispatch {
    use super::*;
    use winter_platform::{
        HostFiles, HostVersionCache, Limits, ReleaseAccess, dispatch_failure_reply,
        prepare_dispatch, run_dispatch,
    };
    use winter_test_harness::{HOST_TARGET, StandIn, write_cached_component};

    const CACHE: &str = "/cache/winter/versions";

    fn env(cwd: &str, target: &'static str) -> DispatchEnv {
        DispatchEnv {
            cwd: cwd.into(),
            config_home: "/xdg".into(),
            cache_home: "/cache".into(),
            target,
            inherited: vec![],
        }
    }

    fn manifest(role: &str, version: &str, target: &str) -> String {
        format!(
            "role = \"{role}\"\nversion = \"{version}\"\ntarget = \"{target}\"\n\
             handoff = 1\nexecutable = \"bin/winter-{role}\"\n"
        )
    }

    fn release(role: &str, version: &str, target: &str) -> String {
        format!("{CACHE}/{role}/{version}/{target}")
    }

    fn cached(files: MemoryFiles, role: &str, version: &str, target: &str) -> MemoryFiles {
        let path = format!("{}/component.toml", release(role, version, target));
        files.with(&path, manifest(role, version, target))
    }

    fn selecting(files: MemoryFiles, file: &str, role: &str, version: &str) -> MemoryFiles {
        files.with(file, format!("[versions]\n{role} = \"{version}\"\n"))
    }

    fn dispatch(
        role: Role,
        env: &DispatchEnv,
        files: &dyn ConfigFiles,
        process: &mut dyn Process,
    ) -> DispatchError {
        let request = DispatchRequest { role, args: vec![] };
        run_dispatch(request, env, files, process).unwrap_err()
    }

    /// The executable the process double received, and the manifests read.
    fn handed_off(role: Role, env: &DispatchEnv, files: &MemoryFiles) -> (PathBuf, Vec<PathBuf>) {
        let mut process = RecordingProcess::default();
        let before = files.reads().len();
        let error = dispatch(role, env, files, &mut process);
        assert!(
            matches!(error, DispatchError::Replacement { .. }),
            "{error:?}"
        );
        let [request] = &process.seen[..] else {
            panic!("expected one request");
        };
        let manifests = files.reads()[before..]
            .iter()
            .filter(|path| path.starts_with("/cache"))
            .cloned()
            .collect();
        (request.executable.clone(), manifests)
    }

    fn assert_runs(role: Role, env: &DispatchEnv, files: &MemoryFiles, name: &str, version: &str) {
        let dir = PathBuf::from(release(name, version, env.target));
        let (executable, manifests) = handed_off(role, env, files);
        assert_eq!(executable, dir.join(format!("bin/winter-{name}")));
        assert_eq!(manifests, [dir.join("component.toml")]);
    }

    const NAMED: [(Role, &str); 3] = [
        (Role::Workspace, "workspace"),
        (Role::Hub, "hub"),
        (Role::Runner, "runner"),
    ];

    #[test]
    fn each_role_dispatches_with_the_others_absent() {
        for (role, name) in NAMED {
            let files = selecting(MemoryFiles::default(), "/work/.winterrc", name, "1.0.0");
            let files = cached(files, name, "1.0.0", "x");
            assert_runs(role, &env("/work", "x"), &files, name, "1.0.0");
        }
    }

    #[test]
    fn versions_and_targets_coexist_and_directories_share_one_release() {
        let mut files = MemoryFiles::default();
        for (cwd, version) in [("/a", "1.0.0"), ("/b", "2.0.0"), ("/c", "1.0.0")] {
            files = selecting(files, &format!("{cwd}/.winterrc"), "hub", version);
        }
        for version in ["1.0.0", "2.0.0"] {
            for target in ["x", "y"] {
                files = cached(files, "hub", version, target);
            }
        }
        for target in ["x", "y"] {
            for (cwd, version) in [("/a", "1.0.0"), ("/b", "2.0.0"), ("/c", "1.0.0")] {
                assert_runs(Role::Hub, &env(cwd, target), &files, "hub", version);
            }
        }
    }

    #[test]
    fn manifest_faults_have_their_own_errors_and_never_reach_the_process() {
        let path = format!("{}/component.toml", release("hub", "1.0.0", "x"));
        let valid = manifest("hub", "1.0.0", "x");
        let selected = || selecting(MemoryFiles::default(), "/work/.winterrc", "hub", "1.0.0");
        let failure = |content: Option<String>| {
            let files = match content {
                Some(content) => selected().with(&path, content),
                None => selected(),
            };
            let mut process = RecordingProcess::default();
            let error = dispatch(Role::Hub, &env("/work", "x"), &files, &mut process);
            assert!(process.seen.is_empty());
            error
        };

        assert!(matches!(failure(None), DispatchError::NotCached { .. }));
        for invalid in [
            "role = [".to_owned(),
            manifest("runner", "1.0.0", "x"),
            manifest("hub", "1.0.1", "x"),
            manifest("hub", "1.0.0", "y"),
            valid.replace("handoff = 1\n", ""),
            valid.replace("bin/winter-hub", "/bin/winter-hub"),
            valid.replace("bin/winter-hub", "../winter-hub"),
        ] {
            let error = failure(Some(invalid));
            assert!(
                matches!(error, DispatchError::InvalidManifest { .. }),
                "{error:?}"
            );
        }
        assert!(matches!(
            failure(Some(valid.replace("handoff = 1", "handoff = 2"))),
            DispatchError::IncompatibleHandoff { handoff: 2, .. }
        ));

        let extended = format!("later = true\n{valid}\n[extra]\nrole = 7\n");
        let files = selected().with(&path, extended);
        assert_runs(Role::Hub, &env("/work", "x"), &files, "hub", "1.0.0");
    }

    #[test]
    fn native_arguments_and_environment_reach_the_process() {
        let native = |bytes: &[u8]| OsString::from_vec(bytes.to_vec());
        let files = selecting(MemoryFiles::default(), "/work/.winterrc", "hub", "1.0.0");
        let files = cached(files, "hub", "1.0.0", "x");
        let mut env = env("/work", "x");
        env.inherited = vec![
            (native(b"K\xfc"), native(b"\xfb")),
            ("WINTER_INVOKED_AS".into(), "stale".into()),
        ];
        let args = vec![native(b"--help"), native(b"a\xfe")];
        let mut process = RecordingProcess::default();

        let request = DispatchRequest {
            role: Role::Hub,
            args: args.clone(),
        };
        run_dispatch(request, &env, &files, &mut process).unwrap_err();

        let [seen] = &process.seen[..] else {
            panic!("expected one request");
        };
        assert_eq!(seen.args, args);
        assert_eq!(
            seen.env,
            [
                env.inherited[0].clone(),
                ("WINTER_INVOKED_AS".into(), "winter hub".into()),
            ]
        );
        assert_eq!(seen.cwd, None);
        assert!(seen.inherited_fds.is_empty());
    }

    /// Reads the host filesystem under `root` only, so no real selection file is ever read.
    struct Confined(PathBuf);

    impl ConfigFiles for Confined {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            if path.starts_with(&self.0) {
                HostFiles.read(path)
            } else {
                Err(io::ErrorKind::NotFound.into())
            }
        }
    }

    fn write(path: &Path, content: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, content).unwrap();
    }

    #[test]
    fn failures_neither_fall_back_nor_write_anything() {
        let root = tempfile::tempdir().unwrap();
        let root = root.path();
        let env = DispatchEnv {
            cwd: root.join("work/app"),
            config_home: root.join("config"),
            cache_home: root.join("cache"),
            target: "x",
            inherited: vec![("PATH".into(), root.join("decoy").into())],
        };
        for name in ["hub", "runner", "workspace"] {
            write(&root.join(format!("decoy/winter-{name}")), "#!/bin/sh\n");
        }
        // Hub's winner is not cached and runner's is; both have other, cached versions at lower
        // precedence. Workspace is cached but selected nowhere.
        write(
            &root.join("config/winter/config.toml"),
            "[versions]\nhub = \"0.9.0\"\nrunner = \"0.9.0\"\n",
        );
        write(
            &root.join("work/.winterrc"),
            "[versions]\nhub = \"1.0.0\"\nrunner = \"1.0.0\"\n",
        );
        write(
            &root.join("work/app/.winterrc"),
            "[versions]\nhub = \"2.0.0\"\nrunner = \"1.1.0\"\n",
        );
        let versions = root.join("cache/winter/versions");
        for (name, version) in [
            ("hub", "0.9.0"),
            ("hub", "1.0.0"),
            ("runner", "0.9.0"),
            ("runner", "1.0.0"),
            ("runner", "1.1.0"),
            ("workspace", "1.0.0"),
        ] {
            write(
                &versions.join(name).join(version).join("x/component.toml"),
                &manifest(name, version, "x"),
            );
        }
        let files = Confined(root.to_owned());
        let before = snapshot(root);

        // Selected but not cached, then nothing selected at all.
        for (role, searched_or_expected) in [
            (Role::Hub, "hub/2.0.0/x"),
            (Role::Workspace, "config/winter/config.toml"),
        ] {
            let mut process = RecordingProcess::default();
            let error = dispatch(role, &env, &files, &mut process);
            let reply = dispatch_failure_reply(error, &env.inherited, ReleaseAccess::Online);
            assert!(process.seen.is_empty());
            assert_eq!(reply.exit_code, 127);
            assert!(reply.stdout.is_empty());
            let text = String::from_utf8(reply.stderr).unwrap();
            assert!(text.starts_with("winter: cannot run "), "{text}");
            assert!(text.contains(searched_or_expected), "{text}");
        }

        // The fixture ships no executable: only the cache path is ever tried.
        for errno in [libc::ENOENT, libc::EACCES] {
            let mut process = RecordingProcess {
                errno: Some(errno),
                ..Default::default()
            };
            let error = dispatch(Role::Runner, &env, &files, &mut process);
            let DispatchError::Replacement { source, .. } = &error else {
                panic!("expected a replacement failure, got {error:?}");
            };
            assert_eq!(source.raw_os_error(), Some(errno));
            let [request] = &process.seen[..] else {
                panic!("expected one request");
            };
            assert_eq!(
                request.executable,
                versions.join("runner/1.1.0/x/bin/winter-runner")
            );
            let reply = dispatch_failure_reply(error, &env.inherited, ReleaseAccess::Online);
            assert_eq!(reply.exit_code, 126);
            assert!(reply.stdout.is_empty());
            let text = String::from_utf8(reply.stderr).unwrap();
            let rc = root.join("work/app/.winterrc");
            let prefix = format!("winter: cannot run runner 1.1.0 (from {}): ", rc.display());
            assert!(text.starts_with(&prefix), "{text}");
        }

        assert_eq!(snapshot(root), before);
    }

    #[test]
    fn a_prepared_dispatch_holds_the_checked_entry_of_the_host_cache() {
        let _gate = locking();
        let tree = tempfile::tempdir().unwrap();
        let cache_home = fs::canonicalize(tree.path()).unwrap().join("cache");
        let executable =
            write_cached_component(&cache_home, "hub", "1.0.0", StandIn::Script("")).unwrap();
        let entry = executable.parent().unwrap().parent().unwrap();
        let files = selecting(MemoryFiles::default(), "/work/.winterrc", "hub", "1.0.0");
        let mut env = env("/work", HOST_TARGET);
        env.cache_home = cache_home;
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let request = DispatchRequest {
            role: Role::Hub,
            args: vec![],
        };

        let prepared = prepare_dispatch(request, &env, &files, &cache)
            .ok()
            .unwrap();

        assert_eq!(prepared.request.executable, executable);
        assert!(
            files
                .reads()
                .iter()
                .all(|path| !path.starts_with(&env.cache_home))
        );
        let directory = fs::File::open(entry).unwrap();
        let exclusive = || {
            // SAFETY: flock takes no pointers, and `directory` is open.
            unsafe { libc::flock(directory.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
        };
        assert!(!exclusive(), "the entry is not held");
        drop(prepared);
        // A concurrent test's child holds the descriptor from its fork until its exec.
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !exclusive() {
            assert!(
                std::time::Instant::now() < deadline,
                "the guard outlived the handoff"
            );
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}

mod install {
    use super::*;
    use winter_platform::{
        Access, CatalogError, CatalogFault, DiscoveryError, InstallError, InstallFailure,
        InstallOutcome, InstallReport, InstallScope, Published, Release, ReleaseCatalog,
        ReleaseSource, Resolution, RoleResult, SourceError, Version, VersionCache, install_reply,
        install_resolved, run_install,
    };

    const CWD: &str = "/srv/app";
    const PIN: &str = "/srv/app/.winter/config.toml";
    const RC: &str = "/srv/.winterrc";
    const USER: &str = "/xdg/winter/config.toml";

    /// What the cache double answers for one role.
    #[derive(Clone, Copy)]
    enum Answer {
        Fetch,
        Warn,
        Present,
        Refuse,
    }

    /// Records each release and cache home, and answers as scripted per role, fetching cleanly
    /// by default.
    #[derive(Default)]
    struct RecordingCache {
        answers: Vec<(Role, Answer)>,
        seen: RefCell<Vec<(Release, PathBuf)>>,
    }

    impl RecordingCache {
        fn answering(answers: &[(Role, Answer)]) -> Self {
            Self {
                answers: answers.to_vec(),
                ..Self::default()
            }
        }

        /// The role and version of each install, in order; the target and cache home are the
        /// ones `run` passes.
        fn installed(&self) -> Vec<(Role, String)> {
            self.seen
                .borrow()
                .iter()
                .map(|(release, cache_home)| {
                    assert_eq!(release.target, "test-target");
                    assert_eq!(cache_home, Path::new("/elsewhere"));
                    (release.role, release.version.as_str().to_owned())
                })
                .collect()
        }
    }

    impl VersionCache for RecordingCache {
        fn install(
            &self,
            release: &Release,
            cache_home: &Path,
            _: &dyn ReleaseSource,
        ) -> Result<InstallOutcome, InstallError> {
            self.seen
                .borrow_mut()
                .push((release.clone(), cache_home.to_owned()));
            let answer = self
                .answers
                .iter()
                .find(|(role, _)| *role == release.role)
                .map_or(Answer::Fetch, |(_, answer)| *answer);
            match answer {
                Answer::Fetch => Ok(InstallOutcome::Fetched { sync_warning: None }),
                Answer::Warn => Ok(InstallOutcome::Fetched {
                    sync_warning: Some(io::Error::other("not synced")),
                }),
                Answer::Present => Ok(InstallOutcome::AlreadyPresent),
                Answer::Refuse => Err(InstallError::Unusable {
                    release: release.clone(),
                    reason: "refused".to_owned(),
                }),
            }
        }
    }

    /// The walk only hands the source to the cache.
    struct UnusedSource;

    impl ReleaseSource for UnusedSource {
        fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
            panic!("the source was called");
        }

        fn download(&self, _: &Release, _: &mut dyn io::Write) -> Result<String, SourceError> {
            panic!("the source was called");
        }
    }

    fn run(scope: InstallScope, files: &MemoryFiles, cache: &RecordingCache) -> InstallReport {
        run_install(
            scope,
            "test-target",
            Path::new("/elsewhere"),
            files,
            cache,
            &UnusedSource,
        )
    }

    fn selected() -> InstallScope {
        InstallScope::Selected(DispatchEnv {
            cwd: CWD.into(),
            config_home: "/xdg".into(),
            cache_home: "/cache".into(),
            target: "test-target",
            inherited: vec![],
        })
    }

    fn named(role: Role, version: &str) -> InstallScope {
        InstallScope::Release(role, Version::parse(version).unwrap())
    }

    fn versions(entries: &[(&str, &str)]) -> String {
        entries
            .iter()
            .fold("[versions]\n".to_owned(), |table, (role, version)| {
                format!("{table}{role} = \"{version}\"\n")
            })
    }

    /// One line per result: the role, its version and how it ended.
    fn summary(results: &[RoleResult]) -> Vec<(Role, Option<&str>, &'static str)> {
        results
            .iter()
            .map(|entry| {
                let ended = match &entry.result {
                    Ok(InstallOutcome::Fetched { sync_warning: None }) => "fetched",
                    Ok(InstallOutcome::Fetched { .. }) => "warned",
                    Ok(InstallOutcome::AlreadyPresent) => "present",
                    Err(InstallFailure::Install(_)) => "failed",
                    Err(InstallFailure::Config(_)) => "config",
                    Err(InstallFailure::Discovery { .. }) => "undiscovered",
                };
                (
                    entry.role,
                    entry.version.as_ref().map(Version::as_str),
                    ended,
                )
            })
            .collect()
    }

    fn expected(installs: &[(Role, &str)]) -> Vec<(Role, String)> {
        installs
            .iter()
            .map(|&(role, version)| (role, version.to_owned()))
            .collect()
    }

    #[test]
    fn selected_roles_install_in_role_order_by_pin_directory_and_user_precedence() {
        let all = |version| {
            versions(&[
                ("workspace", version),
                ("hub", version),
                ("runner", version),
            ])
        };
        let files = MemoryFiles::default()
            .with(PIN, versions(&[("workspace", "1.0.0"), ("hub", "9.0.0")]))
            .with(RC, versions(&[("workspace", "9.0.0"), ("hub", "2.0.0")]))
            .with(USER, all("3.0.0"));
        let cache = RecordingCache::answering(&[(Role::Hub, Answer::Present)]);

        let report = run(selected(), &files, &cache);

        assert_eq!(
            cache.installed(),
            expected(&[
                (Role::Workspace, "1.0.0"),
                (Role::Hub, "2.0.0"),
                (Role::Runner, "3.0.0"),
            ])
        );
        assert_eq!(
            summary(&report.results),
            [
                (Role::Workspace, Some("1.0.0"), "fetched"),
                (Role::Hub, Some("2.0.0"), "present"),
                (Role::Runner, Some("3.0.0"), "fetched"),
            ]
        );
        assert_eq!(report.unselected, None);
    }

    #[test]
    fn an_unreadable_or_invalid_selection_fails_its_role_alone() {
        let rc = versions(&[("hub", "2.0.0"), ("runner", "3.0.0")]);
        for broken in [
            MemoryFiles::default().with(PIN, "not toml ["),
            MemoryFiles::default().with(PIN, versions(&[("workspace", "latest")])),
            MemoryFiles::default().failing(PIN, io::ErrorKind::PermissionDenied),
        ] {
            let files = broken.with(RC, &rc);
            let cache = RecordingCache::default();

            let report = run(selected(), &files, &cache);

            assert_eq!(
                summary(&report.results),
                [
                    (Role::Workspace, None, "config"),
                    (Role::Hub, Some("2.0.0"), "fetched"),
                    (Role::Runner, Some("3.0.0"), "fetched"),
                ]
            );
            assert!(matches!(
                &report.results[0].result,
                Err(InstallFailure::Config(DispatchError::InvalidConfig {
                    role: Role::Workspace,
                    file,
                    ..
                })) if file == Path::new(PIN)
            ));
            assert_eq!(
                cache.installed(),
                expected(&[(Role::Hub, "2.0.0"), (Role::Runner, "3.0.0")])
            );
            assert_eq!(report.unselected, None);
        }
        // A broken file every role reads fails each, and is not "nothing selected".
        let files = MemoryFiles::default().with(RC, "not toml [");
        let cache = RecordingCache::default();
        let report = run(selected(), &files, &cache);
        assert_eq!(
            summary(&report.results),
            [Role::Workspace, Role::Hub, Role::Runner].map(|role| (role, None, "config"))
        );
        assert_eq!(report.unselected, None);
        assert!(cache.installed().is_empty());
    }

    #[test]
    fn a_failed_install_does_not_stop_the_roles_after_it() {
        let files = MemoryFiles::default().with(
            RC,
            versions(&[
                ("workspace", "1.0.0"),
                ("hub", "2.0.0"),
                ("runner", "3.0.0"),
            ]),
        );
        let cache = RecordingCache::answering(&[
            (Role::Workspace, Answer::Refuse),
            (Role::Hub, Answer::Warn),
            (Role::Runner, Answer::Refuse),
        ]);

        let report = run(selected(), &files, &cache);

        assert_eq!(
            summary(&report.results),
            [
                (Role::Workspace, Some("1.0.0"), "failed"),
                (Role::Hub, Some("2.0.0"), "warned"),
                (Role::Runner, Some("3.0.0"), "failed"),
            ]
        );
        assert!(matches!(
            &report.results[1].result,
            Ok(InstallOutcome::Fetched { sync_warning: Some(warning) })
                if warning.to_string() == "not synced"
        ));
        assert_eq!(report.unselected, None);
    }

    #[test]
    fn no_selection_anywhere_lists_each_searched_file_once_in_first_seen_order() {
        let files = MemoryFiles::default();
        let cache = RecordingCache::default();

        let report = run(selected(), &files, &cache);

        assert!(report.results.is_empty() && cache.installed().is_empty());
        let searched = [
            PIN,
            "/srv/.winter/config.toml",
            "/.winter/config.toml",
            "/.winterrc",
            RC,
            "/srv/app/.winterrc",
            USER,
        ];
        assert_eq!(
            report.unselected,
            Some(searched.map(PathBuf::from).to_vec())
        );
    }

    #[test]
    fn one_selected_role_has_the_only_result() {
        let files = MemoryFiles::default().with(USER, versions(&[("hub", "2.0.0")]));
        let cache = RecordingCache::default();

        let report = run(selected(), &files, &cache);

        assert_eq!(
            summary(&report.results),
            [(Role::Hub, Some("2.0.0"), "fetched")]
        );
        assert_eq!(cache.installed(), expected(&[(Role::Hub, "2.0.0")]));
        assert_eq!(report.unselected, None);
    }

    #[test]
    fn a_report_renders_in_role_order_with_its_exit_code() {
        let files = MemoryFiles::default().with(
            RC,
            versions(&[
                ("runner", "3.0.0"),
                ("hub", "2.0.0"),
                ("workspace", "1.0.0"),
            ]),
        );
        let cache = RecordingCache::answering(&[
            (Role::Hub, Answer::Present),
            (Role::Runner, Answer::Refuse),
        ]);

        let reply = install_reply(run(selected(), &files, &cache), &[]);

        assert_eq!(
            String::from_utf8(reply.stdout).unwrap(),
            "workspace 1.0.0 fetched\nhub 2.0.0 already-present\nrunner 3.0.0 failed\n"
        );
        assert_eq!(
            String::from_utf8(reply.stderr).unwrap(),
            "winter: cannot install runner 3.0.0: not a usable component: refused\n"
        );
        assert_eq!(reply.exit_code, 1);
    }

    #[test]
    fn a_named_release_reads_no_selection_file() {
        for (answer, ended) in [
            (Answer::Fetch, "fetched"),
            (Answer::Warn, "warned"),
            (Answer::Present, "present"),
            (Answer::Refuse, "failed"),
        ] {
            let files = MemoryFiles::default().with(RC, "not toml [");
            let cache = RecordingCache::answering(&[(Role::Runner, answer)]);

            let report = run(named(Role::Runner, "4.0.0-rc.1"), &files, &cache);

            assert_eq!(files.reads(), Vec::<PathBuf>::new());
            assert_eq!(cache.installed(), expected(&[(Role::Runner, "4.0.0-rc.1")]));
            assert_eq!(
                summary(&report.results),
                [(Role::Runner, Some("4.0.0-rc.1"), ended)]
            );
            assert_eq!(report.unselected, None);
        }
    }

    /// The versions a catalog double lists, each with its prerelease flag, or a failing page.
    struct Catalog {
        listed: Result<Vec<(&'static str, bool)>, ()>,
        asked: RefCell<Vec<Role>>,
    }

    impl Catalog {
        fn listing(listed: &[(&'static str, bool)]) -> Self {
            Self {
                listed: Ok(listed.to_vec()),
                asked: RefCell::default(),
            }
        }

        fn releases_of_2() -> Self {
            Self::listing(&[("1.0.0", false), ("2.0.0", false), ("3.0.0-rc.1", true)])
        }
    }

    impl ReleaseCatalog for Catalog {
        fn releases(&self, role: Role, _: &'static str) -> Result<Vec<Published>, CatalogError> {
            self.asked.borrow_mut().push(role);
            let listed = self.listed.as_ref().map_err(|()| CatalogError {
                repository: "c5xlabs/winter-fleet",
                page: 2,
                cause: CatalogFault::InvalidPage,
            })?;
            Ok(listed
                .iter()
                .map(|&(version, prerelease)| Published {
                    version: Version::parse(version).unwrap(),
                    prerelease,
                })
                .collect())
        }
    }

    /// [`install_resolved`] of `role`, online when a catalog is given.
    fn resolved(
        role: Role,
        resolution: Resolution,
        files: &MemoryFiles,
        cache: &RecordingCache,
        catalog: Option<&Catalog>,
    ) -> InstallReport {
        let env = DispatchEnv {
            cwd: CWD.into(),
            config_home: "/xdg".into(),
            cache_home: "/elsewhere".into(),
            target: "test-target",
            inherited: vec![],
        };
        let access = catalog.map_or(Access::Offline, |catalog| Access::Online {
            catalog,
            source: &UnusedSource,
        });
        install_resolved(role, resolution, &env, files, cache, access)
    }

    fn read_once(files: &MemoryFiles) {
        let reads = files.reads();
        let mut distinct = reads.clone();
        distinct.sort();
        distinct.dedup();
        assert_eq!(reads.len(), distinct.len(), "{reads:?}");
    }

    #[test]
    fn an_effective_install_honors_its_selection_without_the_catalog() {
        let hub = |version| versions(&[("hub", version)]);
        for (files, role, version) in [
            (
                MemoryFiles::default()
                    .with(PIN, versions(&[("workspace", "1.0.0")]))
                    .with(RC, versions(&[("workspace", "9.0.0")])),
                Role::Workspace,
                "1.0.0",
            ),
            (
                MemoryFiles::default()
                    .with(RC, hub("1.1.0"))
                    .with(USER, hub("9.0.0")),
                Role::Hub,
                "1.1.0",
            ),
            (
                MemoryFiles::default().with(USER, hub("1.2.0")),
                Role::Hub,
                "1.2.0",
            ),
        ] {
            for online in [true, false] {
                let catalog = Catalog::releases_of_2();
                let cache = RecordingCache::default();
                let report = resolved(
                    role,
                    Resolution::Effective,
                    &files,
                    &cache,
                    online.then_some(&catalog),
                );

                assert_eq!(cache.installed(), expected(&[(role, version)]));
                assert_eq!(summary(&report.results), [(role, Some(version), "fetched")]);
                assert_eq!(report.still_selected, None);
                assert!(catalog.asked.borrow().is_empty());
            }
        }
    }

    #[test]
    fn invalid_selection_input_never_becomes_latest() {
        for broken in [
            MemoryFiles::default().with(RC, "not toml ["),
            MemoryFiles::default().with(RC, versions(&[("hub", "latest")])),
            MemoryFiles::default().failing(USER, io::ErrorKind::PermissionDenied),
        ] {
            for resolution in [Resolution::Effective, Resolution::Latest] {
                let catalog = Catalog::releases_of_2();
                let cache = RecordingCache::default();
                let report = resolved(Role::Hub, resolution, &broken, &cache, Some(&catalog));

                assert_eq!(summary(&report.results), [(Role::Hub, None, "config")]);
                assert!(cache.installed().is_empty() && catalog.asked.borrow().is_empty());
            }
        }
    }

    #[test]
    fn an_unselected_role_and_an_explicit_latest_install_the_highest_stable_release() {
        let selected = |version| MemoryFiles::default().with(RC, versions(&[("hub", version)]));
        use Resolution::{Effective, Latest};
        for (files, resolution, survivor) in [
            (MemoryFiles::default(), Effective, None),
            (MemoryFiles::default(), Latest, None),
            (selected("2.0.0"), Latest, None),
            (selected("1.0.0"), Latest, Some("1.0.0")),
        ] {
            let catalog = Catalog::releases_of_2();
            let cache = RecordingCache::default();
            let report = resolved(Role::Hub, resolution, &files, &cache, Some(&catalog));

            assert_eq!(cache.installed(), expected(&[(Role::Hub, "2.0.0")]));
            assert_eq!(*catalog.asked.borrow(), [Role::Hub]);
            let noted = report.still_selected.as_ref();
            assert_eq!(noted.map(|found| found.version.as_str()), survivor);
            read_once(&files);
        }

        // A failed install has no success to note.
        let cache = RecordingCache::answering(&[(Role::Hub, Answer::Refuse)]);
        let catalog = Catalog::releases_of_2();
        let report = resolved(
            Role::Hub,
            Resolution::Latest,
            &selected("1.0.0"),
            &cache,
            Some(&catalog),
        );
        assert_eq!(report.still_selected, None);
    }

    #[test]
    fn an_undiscovered_latest_installs_nothing() {
        let prereleases = Catalog::listing(&[("2.0.0-rc.1", false), ("3.0.0", true)]);
        let failing = Catalog {
            listed: Err(()),
            asked: RefCell::default(),
        };
        for (catalog, want) in [
            (None, "offline"),
            (Some(&prereleases), "no stable"),
            (Some(&failing), "catalog"),
        ] {
            let cache = RecordingCache::default();
            let files = MemoryFiles::default();
            let report = resolved(Role::Runner, Resolution::Effective, &files, &cache, catalog);

            assert_eq!(
                summary(&report.results),
                [(Role::Runner, None, "undiscovered")]
            );
            let Err(InstallFailure::Discovery {
                role: Role::Runner,
                target: "test-target",
                error,
            }) = &report.results[0].result
            else {
                panic!("expected a discovery failure");
            };
            let found = match error {
                DiscoveryError::OfflineCatalog => "offline",
                DiscoveryError::NoStable => "no stable",
                DiscoveryError::Catalog(_) => "catalog",
            };
            assert_eq!(found, want);
            assert!(cache.installed().is_empty());
        }
    }

    #[test]
    fn the_selected_walk_reads_each_selection_file_once() {
        let files = MemoryFiles::default().with(RC, versions(&[("hub", "2.0.0")]));
        run(selected(), &files, &RecordingCache::default());
        assert!(files.reads().contains(&PathBuf::from(USER)));
        read_once(&files);
    }
}

#[cfg(feature = "dev-sample")]
mod sample {
    use super::*;
    use winter_platform::{LaunchError, SAMPLE_PATH_ENV, launch_failure_reply, run_sample};

    fn handoff(
        args: Vec<OsString>,
        path: Option<OsString>,
        process: &mut RecordingProcess,
    ) -> Result<Infallible, LaunchError> {
        let Request::Sample(request) = foundation(args).unwrap() else {
            panic!("expected sample request");
        };
        let mut inherited = vec![(OsString::from("KEEP"), OsString::from_vec(vec![0xfe]))];
        inherited.extend(path.map(|path| (SAMPLE_PATH_ENV.into(), path)));
        run_sample(request, inherited, process)
    }

    #[test]
    fn absolute_path_and_raw_tail_reach_the_process_unchanged() {
        let path = OsString::from_vec(b"/opt/my sample/\xff".to_vec());
        let mut tail = argv(&["sample", "--help", "--", ""]);
        tail.push(OsString::from_vec(vec![0xff]));
        let mut process = RecordingProcess::default();
        let error = handoff(tail.clone(), Some(path.clone()), &mut process).unwrap_err();
        assert_eq!(process.seen.len(), 1);
        assert_eq!(process.seen[0].executable.as_os_str(), path);
        assert_eq!(process.seen[0].args, tail[2..].to_vec());
        assert_eq!(
            process.seen[0].env,
            [(OsString::from("KEEP"), OsString::from_vec(vec![0xfe]))]
        );
        assert_eq!(process.seen[0].cwd, None);
        assert!(process.seen[0].inherited_fds.is_empty());
        let LaunchError::Replacement { source, .. } = &error else {
            panic!("expected replacement failure, got {error:?}");
        };
        assert_eq!(source.raw_os_error(), Some(libc::ENOEXEC));
        let reply = launch_failure_reply(error);
        assert_eq!(reply.exit_code, 1);
        assert!(reply.stdout.is_empty());
        let text = String::from_utf8_lossy(&reply.stderr);
        assert!(text.contains("development sample handoff failed"), "{text}");
        assert!(text.contains("/opt/my sample/"), "{text}");
        assert!(
            text.contains("os error 8") || text.contains("Exec format"),
            "{text}"
        );
    }

    #[test]
    fn invalid_paths_never_reach_the_process() {
        for (path, relative) in [
            (None, false),
            (Some(OsString::new()), false),
            (Some(OsString::from("rel/path")), true),
        ] {
            let mut process = RecordingProcess::default();
            let error = handoff(argv(&["sample"]), path, &mut process).unwrap_err();
            assert!(process.seen.is_empty());
            assert_eq!(matches!(error, LaunchError::RelativePath(_)), relative);
            let reply = launch_failure_reply(error);
            assert_eq!(reply.exit_code, 1);
            assert!(reply.stdout.is_empty());
            assert!(String::from_utf8_lossy(&reply.stderr).contains(SAMPLE_PATH_ENV));
        }
    }
}

mod legacy_launch {
    use std::fs;

    use winter_platform::{
        HostLegacySetup, LegacyEnv, LegacyError, legacy_failure_reply, run_legacy,
    };

    use super::*;
    use winter_test_harness::{
        StandIn, UvEnd, enable_legacy, write_legacy_source, write_script, write_stub_uv,
    };

    /// Records the request, drops it as a failed replacement does and fails with `errno`.
    struct Failing {
        errno: i32,
        seen: Vec<Seen>,
    }

    /// Everything about a request but its descriptors, which are only counted.
    struct Seen {
        executable: PathBuf,
        args: Vec<OsString>,
        cwd: Option<PathBuf>,
        env: Vec<(OsString, OsString)>,
        inherited_fds: usize,
    }

    impl Process for Failing {
        fn replace(&mut self, request: ExecRequest) -> io::Result<Infallible> {
            self.seen.push(Seen {
                executable: request.executable,
                args: request.args,
                cwd: request.cwd,
                env: request.env,
                inherited_fds: request.inherited_fds.len(),
            });
            Err(io::Error::from_raw_os_error(self.errno))
        }
    }

    /// Whether nobody holds the lease on `lease_file`.
    fn lease_is_free(lease_file: &Path) -> bool {
        let file = fs::File::open(lease_file).unwrap();
        // SAFETY: flock takes no pointers, and `file` is open.
        unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
    }

    #[test]
    fn a_stale_workspace_is_synchronized_once_and_handed_to_the_process_port() {
        let _gate = spawning();
        let tree = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tree.path()).unwrap();
        let ws = root.join("ws");
        let cli = write_legacy_source(&ws).unwrap();
        enable_legacy(&ws).unwrap();
        let bin = root.join("bin");
        write_stub_uv(&bin, StandIn::Script(""), UvEnd::Success).unwrap();
        let marker = root.join("decoy-ran");
        let decoy = format!(": > '{}'", marker.display());
        write_script(&bin.join("winter"), &decoy).unwrap();
        write_script(&ws.join("winter"), &decoy).unwrap();

        let runs = root.join("runs");
        let path = std::env::join_paths([bin.clone(), "/usr/bin".into(), "/bin".into()]).unwrap();
        let env = LegacyEnv {
            cwd: ws.clone(),
            inherited: vec![
                ("PATH".into(), path.clone()),
                ("RUNS".into(), runs.clone().into()),
                ("PYTHONHOME".into(), "/python".into()),
                ("WINTER_INVOKED_AS".into(), "winter".into()),
            ],
            launch_time: "1700000000".into(),
        };
        let request = LegacyRequest {
            args: vec!["--verbose".into(), "init".into(), "--json".into()],
            source_override: None,
            init_index: Some(1),
        };
        let venv = cli.join(".venv");
        let mut venv_path = venv.join("bin").into_os_string();
        venv_path.push(":");
        venv_path.push(&path);
        let mut expected: Vec<(OsString, OsString)> = vec![
            ("PATH".into(), venv_path),
            ("RUNS".into(), runs.clone().into()),
            ("VIRTUAL_ENV".into(), venv.clone().into()),
            ("WINTER_INVOCATION_CWD".into(), ws.clone().into()),
            ("WINTER_LAUNCH_TIME".into(), "1700000000".into()),
        ];
        expected.sort();

        for (errno, exit_code) in [(libc::ENOENT, 127), (libc::EACCES, 126)] {
            let mut process = Failing {
                errno,
                seen: Vec::new(),
            };
            let error =
                run_legacy(request.clone(), &env, &mut HostLegacySetup, &mut process).unwrap_err();
            let [seen] = &process.seen[..] else {
                panic!("expected one replacement, and no retry");
            };
            assert_eq!(seen.executable, venv.join("bin/winter"));
            assert_eq!(seen.args, ["--verbose", "ws", "init", "--json"]);
            assert_eq!(seen.cwd.as_ref(), Some(&cli));
            let mut inherited = seen.env.clone();
            inherited.sort();
            assert_eq!(inherited, expected);
            assert_eq!(seen.inherited_fds, 1);
            assert!(
                matches!(&error, LegacyError::Replacement { executable, .. }
                    if *executable == venv.join("bin/winter")),
                "{error:?}"
            );
            assert_eq!(legacy_failure_reply(error).exit_code, exit_code);
            assert!(lease_is_free(&cli.join(".venv.winter-launch.lock")));
        }
        // The second launch found the venv warm.
        assert_eq!(fs::read_to_string(runs).unwrap(), "run\n");
        assert!(!marker.exists());
    }
}

#[path = "component/defaults.rs"]
mod defaults;
mod lock_holder {
    pub(super) use winter_test_harness::lock_holder::hold_lock;

    #[test]
    fn lock_holder_child() {
        winter_test_harness::lock_holder::lock_holder_child();
    }
}

mod version_cache {
    use std::cell::RefCell;
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    use std::time::Duration;

    use sha2::{Digest, Sha256};
    use winter_platform::{
        HostFiles, HostVersionCache, InstallError, InstallOutcome, Limits, Release, ReleaseSource,
        SourceError, Version, VersionCache, prepare,
    };
    use winter_test_harness::{
        ArchiveVariant, FixtureArchive, HOST_TARGET, RuntimeFixture, StandIn, Termination,
        build_fixture_archive, write_cached_component,
    };

    use super::lock_holder::hold_lock;
    use super::*;

    const FORK_URL: &str =
        "https://example.invalid/fork-owner/fork-repo/releases/download/v1.2.3/a.tar.xz";

    /// Serves one archive and records its calls.
    struct Double<'a> {
        bytes: Vec<u8>,
        sum: [u8; 32],
        url: String,
        unknown: bool,
        size_fault: bool,
        calls: RefCell<Vec<&'static str>>,
        /// Runs during the checksum request, between the two judgements of an install.
        on_checksum: Option<Box<dyn Fn() + 'a>>,
    }

    impl Double<'_> {
        fn of(archive: &FixtureArchive) -> Self {
            Self::serving(archive.archive.clone())
        }

        fn serving(bytes: Vec<u8>) -> Self {
            Self {
                sum: Sha256::digest(&bytes).into(),
                bytes,
                url: FORK_URL.to_owned(),
                unknown: false,
                size_fault: false,
                calls: RefCell::default(),
                on_checksum: None,
            }
        }

        fn calls(&self) -> Vec<&'static str> {
            self.calls.borrow().clone()
        }
    }

    impl ReleaseSource for Double<'_> {
        fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
            self.calls.borrow_mut().push("checksum");
            if let Some(plant) = &self.on_checksum {
                plant();
            }
            if self.unknown {
                return Err(SourceError::UnknownVersion {
                    repository: "fork-owner/fork-repo".to_owned(),
                });
            }
            Ok(self.sum)
        }

        fn download(&self, _: &Release, into: &mut dyn io::Write) -> Result<String, SourceError> {
            self.calls.borrow_mut().push("download");
            let network = |detail: String, bound| SourceError::Network {
                url: self.url.clone(),
                detail,
                bound,
            };
            if self.size_fault {
                return Err(network(
                    "too large".to_owned(),
                    Some(winter_platform::Bound::Size),
                ));
            }
            into.write_all(&self.bytes)
                .map_err(|error| network(error.to_string(), None))?;
            Ok(self.url.clone())
        }
    }

    fn archive(variant: ArchiveVariant) -> FixtureArchive {
        let body = format!("#!/bin/sh\n: > '{}'\n", marker().display());
        build_fixture_archive("winter-hub", HOST_TARGET, body.as_bytes(), variant).unwrap()
    }

    /// Never created: the archived executable would create it by running.
    fn marker() -> PathBuf {
        PathBuf::from("/nonexistent-winter-fixture/archived-executable-ran")
    }

    fn release(role: Role, version: &str) -> Release {
        Release {
            role,
            version: Version::parse(version).unwrap(),
            target: HOST_TARGET,
        }
    }

    fn hub() -> Release {
        release(Role::Hub, "1.2.3")
    }

    fn quick() -> Limits {
        Limits {
            lock_wait: Duration::from_millis(300),
            lock_poll: Duration::from_millis(20),
            ..Limits::DEFAULT
        }
    }

    struct Tree {
        _dir: tempfile::TempDir,
        cache: PathBuf,
    }

    impl Tree {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let cache = fs::canonicalize(dir.path()).unwrap().join("cache");
            fs::create_dir_all(&cache).unwrap();
            Self { _dir: dir, cache }
        }

        fn versions(&self) -> PathBuf {
            self.cache.join("winter/versions")
        }

        fn version_dir(&self, role: &str, version: &str) -> PathBuf {
            self.versions().join(role).join(version)
        }

        fn entry(&self) -> PathBuf {
            self.version_dir("hub", "1.2.3").join(HOST_TARGET)
        }

        fn lock(&self) -> PathBuf {
            self.version_dir("hub", "1.2.3")
                .join(format!("{HOST_TARGET}.lock"))
        }

        fn install(
            &self,
            limits: Limits,
            release: &Release,
            source: &dyn ReleaseSource,
        ) -> Result<InstallOutcome, InstallError> {
            HostVersionCache::new(&HostFiles, limits).install(release, &self.cache, source)
        }

        /// Everything in the tree except the hub release's own version directory.
        fn elsewhere(&self) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
            let own = self.version_dir("hub", "1.2.3");
            snapshot(&self.cache)
                .into_iter()
                .filter(|(path, _)| !path.starts_with(&own) && *path != own)
                .collect()
        }

        /// Paths under the hub release's version directory.
        fn own(&self) -> Vec<PathBuf> {
            let own = self.version_dir("hub", "1.2.3");
            if !own.exists() {
                return Vec::new();
            }
            snapshot(&own).into_keys().collect()
        }

        /// Seeds entries of other roles, versions and targets.
        fn seed_others(&self) {
            write_cached_component(&self.cache, "runner", "1.2.3", StandIn::Script("")).unwrap();
            write_cached_component(&self.cache, "hub", "1.2.4", StandIn::Script("")).unwrap();
            let other = self.version_dir("hub", "1.2.3").join("other-target");
            fs::create_dir_all(&other).unwrap();
            fs::write(other.join("component.toml"), "other").unwrap();
        }
    }

    fn selection() -> Selection {
        Selection {
            role: Role::Hub,
            version: Version::parse("1.2.3").unwrap(),
            source: SelectionSource::Pin {
                file: "/pin".into(),
            },
        }
    }

    fn dispatch_env(tree: &Tree) -> DispatchEnv {
        DispatchEnv {
            cwd: "/work".into(),
            config_home: "/xdg".into(),
            cache_home: tree.cache.clone(),
            target: HOST_TARGET,
            inherited: vec![],
        }
    }

    fn assert_left_nothing(tree: &Tree) {
        let own: Vec<_> = tree
            .own()
            .into_iter()
            .filter(|path| {
                !path
                    .components()
                    .any(|part| part.as_os_str() == "other-target")
            })
            .collect();
        assert_eq!(own, [tree.lock()], "only the persistent lock stays");
    }

    #[test]
    fn a_fixture_release_installs_as_an_entry_dispatch_accepts() {
        let _gate = locking();
        let tree = Tree::new();
        tree.seed_others();
        let before = tree.elsewhere();
        for variant in [
            ArchiveVariant::Valid,
            ArchiveVariant::PaxUser,
            ArchiveVariant::PaxQuarantine,
        ] {
            let tree = Tree::new();
            let source = Double::of(&archive(variant));
            let outcome = tree.install(Limits::DEFAULT, &hub(), &source).unwrap();
            assert!(matches!(
                outcome,
                InstallOutcome::Fetched { sync_warning: None }
            ));
            assert_eq!(source.calls(), ["checksum", "download"]);

            let request = DispatchRequest {
                role: Role::Hub,
                args: vec![],
            };
            let prepared =
                prepare(&selection(), request, &dispatch_env(&tree), &HostFiles).unwrap();
            let executable = tree.entry().join("winter-hub");
            assert_eq!(prepared.executable, executable);
            let meta = fs::symlink_metadata(&executable).unwrap();
            assert!(meta.is_file());
            assert_eq!(meta.permissions().mode() & 0o7777, 0o755);
            assert!(!marker().exists());
            assert_eq!(
                fs::read_to_string(tree.entry().join("component.toml")).unwrap(),
                format!(
                    "role = \"hub\"\nversion = \"1.2.3\"\ntarget = \"{HOST_TARGET}\"\n\
                     handoff = 1\nexecutable = \"winter-hub\"\n"
                )
            );
            for name in ["LICENSE", "THIRD-PARTY-NOTICES.md"] {
                let meta = fs::metadata(tree.entry().join(name)).unwrap();
                assert_eq!(meta.permissions().mode() & 0o7777, 0o644);
                assert!(
                    meta.mtime() > 86_400 * 365,
                    "the archive's time was applied"
                );
            }
            assert_no_attributes(&executable);
            assert_eq!(tree.own(), {
                let mut own = vec![tree.lock(), tree.entry()];
                own.extend(
                    [
                        "LICENSE",
                        "THIRD-PARTY-NOTICES.md",
                        "component.toml",
                        "winter-hub",
                    ]
                    .map(|name| tree.entry().join(name)),
                );
                own.sort();
                own
            });
            assert_eq!(fs::metadata(tree.lock()).unwrap().len(), 0);
        }
        // Other entries were never part of these trees; seeding one tree shows they are untouched.
        let source = Double::of(&archive(ArchiveVariant::Valid));
        tree.install(Limits::DEFAULT, &hub(), &source).unwrap();
        assert_eq!(tree.elsewhere(), before);
    }

    #[cfg(target_os = "linux")]
    fn assert_no_attributes(path: &Path) {
        use std::os::unix::ffi::OsStrExt;
        let name = std::ffi::CString::new(path.as_os_str().as_bytes()).unwrap();
        let mut names = [0u8; 4096];
        // SAFETY: `name` is a NUL-terminated path and `names` is writable for its length.
        let size =
            unsafe { libc::llistxattr(name.as_ptr(), names.as_mut_ptr().cast(), names.len()) };
        assert!(size >= 0, "{}", io::Error::last_os_error());
        // The kernel may label a file itself, in `security.`; the archive's PAX records name
        // `user.` and the quarantine.
        for attribute in names[..size as usize].split(|byte| *byte == 0) {
            let attribute = String::from_utf8_lossy(attribute);
            assert!(
                !attribute.starts_with("user.") && !attribute.contains("quarantine"),
                "the archive's attribute {attribute} was applied"
            );
        }
    }

    #[cfg(not(target_os = "linux"))]
    fn assert_no_attributes(_: &Path) {}

    #[test]
    fn a_present_release_is_already_present_with_no_source_call() {
        let _gate = locking();
        let tree = Tree::new();
        tree.seed_others();
        write_cached_component(&tree.cache, "hub", "1.2.3", StandIn::Script("")).unwrap();
        let before = snapshot(&tree.cache);
        let source = Double::of(&archive(ArchiveVariant::Valid));
        let outcome = tree.install(Limits::DEFAULT, &hub(), &source).unwrap();
        assert!(matches!(outcome, InstallOutcome::AlreadyPresent));
        assert!(source.calls().is_empty());
        assert_eq!(snapshot(&tree.cache), before);
    }

    /// An entry the check refuses, by what is wrong with it.
    const REFUSED: [&str; 10] = [
        "no manifest",
        "invalid manifest",
        "non-directory",
        "newer handoff",
        "missing executable",
        "linked entry",
        "linked role directory",
        "linked manifest",
        "linked executable",
        "dangling entry link",
    ];

    /// Puts the hub entry named by `case` into `tree`, with what its links name under `aside`.
    fn plant_refused(tree: &Tree, aside: &Tree, case: &str) {
        let entry = tree.entry();
        let write_valid = |tree: &Tree| {
            write_cached_component(&tree.cache, "hub", "1.2.3", StandIn::Script("")).unwrap()
        };
        let link_aside = |path: PathBuf| {
            let moved = aside.cache.join("moved");
            fs::rename(&path, &moved).unwrap();
            symlink(moved, path).unwrap();
        };
        match case {
            "no manifest" => fs::create_dir_all(entry.join("bin")).unwrap(),
            "invalid manifest" => {
                fs::create_dir_all(&entry).unwrap();
                fs::write(entry.join("component.toml"), "role = [").unwrap();
            }
            "non-directory" => {
                fs::create_dir_all(entry.parent().unwrap()).unwrap();
                fs::write(&entry, "a file").unwrap();
            }
            "newer handoff" => {
                write_valid(tree);
                let manifest = entry.join("component.toml");
                let text = fs::read_to_string(&manifest).unwrap();
                fs::write(manifest, text.replace("handoff = 1", "handoff = 2")).unwrap();
            }
            "missing executable" => {
                fs::remove_file(write_valid(tree)).unwrap();
            }
            "linked entry" => {
                write_valid(tree);
                link_aside(entry);
            }
            "linked role directory" => {
                write_valid(tree);
                link_aside(tree.versions().join("hub"));
            }
            "linked manifest" => {
                write_valid(tree);
                link_aside(entry.join("component.toml"));
            }
            "linked executable" => link_aside(write_valid(tree)),
            "dangling entry link" => {
                fs::create_dir_all(entry.parent().unwrap()).unwrap();
                symlink(aside.entry(), entry).unwrap();
            }
            other => panic!("unknown case {other}"),
        }
    }

    fn assert_refused(tree: &Tree, case: &str, error: &InstallError) {
        let entry = tree.entry();
        match (case, error) {
            (
                "newer handoff",
                InstallError::NeedsNewerWinter {
                    entry: named,
                    declared: 2,
                    ..
                },
            ) => assert_eq!(named.as_deref(), Some(entry.as_path())),
            ("newer handoff", other) => panic!("{other:?}"),
            (case, InstallError::UnsafeEntry { dir, path, .. })
                if case.contains("link") || case == "non-directory" =>
            {
                assert_eq!(*dir, entry, "{case}");
                let linked = fs::symlink_metadata(path).unwrap().is_symlink();
                assert_eq!(linked, case != "non-directory", "{case}");
                assert!(
                    entry.starts_with(path) || path.starts_with(&entry),
                    "{case}"
                );
                assert!(error.to_string().contains(path.to_str().unwrap()));
            }
            (case, other) if case.contains("link") || case == "non-directory" => {
                panic!("{case}: {other:?}")
            }
            (_, InstallError::InvalidEntry { dir, .. }) => assert_eq!(*dir, entry),
            (_, other) => panic!("{case}: {other:?}"),
        }
        assert!(error.to_string().contains(entry.to_str().unwrap()));
    }

    #[test]
    fn an_existing_entry_the_check_refuses_fails_naming_it_and_is_left_alone() {
        let _gate = locking();
        for case in REFUSED {
            let tree = Tree::new();
            let aside = Tree::new();
            tree.seed_others();
            // The other hub release goes aside with the role directory in one case.
            plant_refused(&tree, &aside, case);
            let before = (snapshot(&tree.cache), snapshot(&aside.cache));
            let source = Double::of(&archive(ArchiveVariant::Valid));
            let error = tree.install(Limits::DEFAULT, &hub(), &source).unwrap_err();
            assert_refused(&tree, case, &error);
            assert!(source.calls().is_empty(), "{case}");
            assert_eq!(
                (snapshot(&tree.cache), snapshot(&aside.cache)),
                before,
                "{case}"
            );
        }
    }

    #[test]
    fn an_unsafe_entry_is_refused_without_taking_a_lock_behind_its_link() {
        let _gate = locking();
        let tree = Tree::new();
        let aside = Tree::new();
        plant_refused(&tree, &aside, "linked role directory");
        let behind = fs::File::create(tree.lock()).unwrap();
        behind.lock().unwrap();
        let limits = Limits {
            lock_wait: Duration::ZERO,
            ..Limits::DEFAULT
        };
        let source = Double::of(&archive(ArchiveVariant::Valid));
        let error = tree.install(limits, &hub(), &source).unwrap_err();
        assert_refused(&tree, "linked role directory", &error);
    }

    #[test]
    fn an_entry_that_turns_up_before_the_lock_is_judged_the_same_way() {
        let _gate = locking();
        for case in REFUSED {
            let tree = Tree::new();
            let aside = Tree::new();
            let planted = RefCell::new(None);
            let mut source = Double::of(&archive(ArchiveVariant::Valid));
            source.on_checksum = Some(Box::new(|| {
                plant_refused(&tree, &aside, case);
                *planted.borrow_mut() = Some((snapshot(&tree.cache), snapshot(&aside.cache)));
            }));
            let error = tree.install(Limits::DEFAULT, &hub(), &source).unwrap_err();
            assert_refused(&tree, case, &error);
            assert_eq!(source.calls(), ["checksum"], "{case}");
            let (mut after, after_aside) = (snapshot(&tree.cache), snapshot(&aside.cache));
            // The lock is the one thing the install adds, and never behind a linked
            // directory.
            let lock = after.remove(&tree.lock());
            assert_eq!(lock.is_some(), case != "linked role directory", "{case}");
            assert_eq!(Some((after, after_aside)), planted.take(), "{case}");
        }
    }

    #[test]
    fn a_defective_release_fails_as_the_flow_names_and_leaves_nothing_but_the_lock() {
        let _gate = locking();
        let small = |limits: Limits| limits;
        type Check = fn(&InstallError) -> bool;
        let unusable: Check = |error| matches!(error, InstallError::Unusable { .. });
        let cases: Vec<(&str, ArchiveVariant, Limits, Check)> = vec![
            (
                "absolute path",
                ArchiveVariant::AbsolutePath,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "parent path",
                ArchiveVariant::ParentPath,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "symlink",
                ArchiveVariant::Symlink,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "hardlink",
                ArchiveVariant::Hardlink,
                Limits::DEFAULT,
                unusable,
            ),
            ("device", ArchiveVariant::Device, Limits::DEFAULT, unusable),
            ("fifo", ArchiveVariant::Fifo, Limits::DEFAULT, unusable),
            (
                "second root",
                ArchiveVariant::SecondRoot,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "missing declaration",
                ArchiveVariant::MissingDeclaration,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "malformed declaration",
                ArchiveVariant::MalformedDeclaration,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "handoff zero",
                ArchiveVariant::HandoffZero,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "outside executable",
                ArchiveVariant::OutsideExecutable,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "missing executable",
                ArchiveVariant::MissingExecutable,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "mode 0644",
                ArchiveVariant::Mode0644,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "mode 0655",
                ArchiveVariant::Mode0655,
                Limits::DEFAULT,
                unusable,
            ),
            (
                "newer handoff",
                ArchiveVariant::UnsupportedHandoff,
                Limits::DEFAULT,
                |error| {
                    matches!(
                        error,
                        InstallError::NeedsNewerWinter {
                            entry: None,
                            declared: 2,
                            supported: 1,
                            ..
                        }
                    )
                },
            ),
            (
                "download bound",
                ArchiveVariant::DownloadedOver(8192),
                small(Limits {
                    archive: 4096,
                    ..Limits::DEFAULT
                }),
                unusable,
            ),
            (
                "extracted bound",
                ArchiveVariant::ExtractedOver(1 << 20),
                small(Limits {
                    extracted: 64 << 10,
                    ..Limits::DEFAULT
                }),
                unusable,
            ),
            (
                "decoder memory",
                ArchiveVariant::DictionarySize(1 << 30),
                small(Limits {
                    decoder_memory: 1 << 20,
                    ..Limits::DEFAULT
                }),
                unusable,
            ),
        ];
        for (name, variant, limits, check) in cases {
            let tree = Tree::new();
            tree.seed_others();
            let before = tree.elsewhere();
            let source = Double::of(&archive(variant));
            let error = tree.install(limits, &hub(), &source).unwrap_err();
            assert!(check(&error), "{name}: {error:?}");
            assert_left_nothing(&tree);
            assert_eq!(tree.elsewhere(), before, "{name}");
        }
    }

    #[test]
    fn a_corrupt_or_truncated_download_fails_and_leaves_nothing_but_the_lock() {
        let _gate = locking();
        let valid = archive(ArchiveVariant::Valid);

        let tree = Tree::new();
        let mut corrupt = Double::of(&valid);
        corrupt.sum = [7; 32];
        let error = tree.install(Limits::DEFAULT, &hub(), &corrupt).unwrap_err();
        // The URL is the one the source returned, whatever repository that names.
        assert!(
            matches!(&error, InstallError::ChecksumMismatch { url, .. } if url == FORK_URL),
            "{error:?}"
        );
        assert_left_nothing(&tree);

        let tree = Tree::new();
        let cut = valid.archive[..valid.archive.len() / 2].to_vec();
        let error = tree
            .install(Limits::DEFAULT, &hub(), &Double::serving(cut))
            .unwrap_err();
        assert!(matches!(error, InstallError::Unusable { .. }), "{error:?}");
        assert_left_nothing(&tree);

        // A source that reports its own size bound is not a network fault.
        let tree = Tree::new();
        let mut oversized = Double::of(&valid);
        oversized.size_fault = true;
        let error = tree
            .install(Limits::DEFAULT, &hub(), &oversized)
            .unwrap_err();
        assert!(matches!(error, InstallError::Unusable { .. }), "{error:?}");
        assert_left_nothing(&tree);
    }

    #[test]
    fn an_unknown_version_creates_no_directory() {
        let _gate = locking();
        let tree = Tree::new();
        let mut source = Double::of(&archive(ArchiveVariant::Valid));
        source.unknown = true;
        let error = tree.install(Limits::DEFAULT, &hub(), &source).unwrap_err();
        assert!(matches!(
            error,
            InstallError::Source {
                cause: SourceError::UnknownVersion { .. },
                ..
            }
        ));
        assert_eq!(source.calls(), ["checksum"]);
        assert!(snapshot(&tree.cache).is_empty());
    }

    #[test]
    fn an_owner_executable_keeps_its_mode() {
        let _gate = locking();
        let tree = Tree::new();
        let source = Double::of(&archive(ArchiveVariant::Mode0700));
        tree.install(Limits::DEFAULT, &hub(), &source).unwrap();
        let mode = fs::metadata(tree.entry().join("winter-hub"))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o7777, 0o700);
    }

    #[test]
    fn a_held_lock_times_out_and_dead_staging_is_swept() {
        let _gate = spawning();
        let tree = Tree::new();
        let own = tree.version_dir("hub", "1.2.3");
        fs::create_dir_all(&own).unwrap();
        let dead = own.join(format!(".staging-{HOST_TARGET}-4242"));
        let alien = own.join(".staging-other-target-4242");
        for dir in [&dead, &alien] {
            fs::create_dir_all(dir.join("entry")).unwrap();
            fs::write(dir.join("archive.tar.xz"), "dead").unwrap();
        }
        let runtime = RuntimeFixture::new().unwrap();
        let release_file = runtime.path().join("release-the-lock");
        let holder = hold_lock(&runtime, &tree.lock(), &release_file);

        let source = Double::of(&archive(ArchiveVariant::Valid));
        let error = tree.install(quick(), &hub(), &source).unwrap_err();
        assert!(
            matches!(&error, InstallError::LockTimeout { lock, .. } if *lock == tree.lock()),
            "{error:?}"
        );
        assert_eq!(source.calls(), ["checksum"]);
        assert!(dead.exists(), "only a lock holder sweeps");

        fs::write(&release_file, "").unwrap();
        let observation = holder.finish().unwrap();
        assert_eq!(observation.termination, Termination::Code(0));

        // A fetch removes this target's dead staging and no other's.
        tree.install(quick(), &hub(), &source).unwrap();
        assert!(!dead.exists());
        assert!(alien.exists());

        // An install of the present release does too, when the lock is free.
        fs::create_dir_all(dead.join("entry")).unwrap();
        let source = Double::of(&archive(ArchiveVariant::Valid));
        let outcome = tree.install(quick(), &hub(), &source).unwrap();
        assert!(matches!(outcome, InstallOutcome::AlreadyPresent));
        assert!(source.calls().is_empty());
        assert!(!dead.exists());
        assert!(alien.exists());
    }

    #[test]
    fn a_present_release_without_a_lock_file_is_not_swept_and_gains_none() {
        let _gate = locking();
        let tree = Tree::new();
        write_cached_component(&tree.cache, "hub", "1.2.3", StandIn::Script("")).unwrap();
        let dead = tree
            .version_dir("hub", "1.2.3")
            .join(format!(".staging-{HOST_TARGET}-1"));
        fs::create_dir_all(&dead).unwrap();
        let source = Double::of(&archive(ArchiveVariant::Valid));
        tree.install(Limits::DEFAULT, &hub(), &source).unwrap();
        assert!(dead.exists());
        assert!(!tree.lock().exists());
    }
}

mod capture {
    use super::*;
    use winter_platform::{CaptureError, XdgHomes, capture_failure_reply, xdg_homes};

    fn snapshot(entries: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        entries
            .iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }

    #[test]
    fn xdg_homes_come_from_the_snapshot_alone() {
        let derived = |entries: &[(&str, &str)]| xdg_homes(&snapshot(entries)).unwrap();
        let homes = |config: &str, cache: &str| XdgHomes {
            config_home: config.into(),
            cache_home: cache.into(),
        };
        assert_eq!(
            derived(&[("XDG_CONFIG_HOME", "/c"), ("XDG_CACHE_HOME", "/k")]),
            homes("/c", "/k")
        );
        for ignored in ["", "relative"] {
            assert_eq!(
                derived(&[
                    ("HOME", "/h"),
                    ("XDG_CONFIG_HOME", ignored),
                    ("XDG_CACHE_HOME", ignored),
                ]),
                homes("/h/.config", "/h/.cache")
            );
        }
        for home in [&[][..], &[("HOME", "")], &[("HOME", "rel")]] {
            assert!(matches!(
                xdg_homes(&snapshot(home)),
                Err(CaptureError::Home { .. })
            ));
        }
    }

    #[test]
    fn capture_failures_name_their_route_and_exit_126() {
        for (role, prefix) in [
            (Some(Role::Runner), "winter: cannot run runner: "),
            (None, "winter: cannot run legacy workspace: "),
        ] {
            let error = CaptureError::WorkingDirectory(io::ErrorKind::NotFound.into());
            let reply = capture_failure_reply(role, error);
            assert_eq!(reply.exit_code, 126);
            assert!(reply.stdout.is_empty());
            let text = String::from_utf8(reply.stderr).unwrap();
            assert!(text.starts_with(prefix) && text.ends_with('\n'), "{text}");
        }
    }
}
