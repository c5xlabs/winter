use std::cell::RefCell;
use std::collections::HashMap;
use std::convert::Infallible;
use std::ffi::OsString;
use std::io::{self, Read};
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use winter_platform::{
    CliIdentity, ConfigFiles, Control, DispatchEnv, DispatchError, DispatchRequest, ExecRequest,
    LegacyRequest, Process, Reply, Request, Role, Route, Selection, SelectionSource, classify,
    control_reply, resolve, usage_reply,
};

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
        #[cfg(feature = "dev-sample")]
        Ok(Request::Sample(_)) => panic!("unexpected sample request"),
        Err(error) => usage_reply(error),
    }
}

#[test]
fn facade_help_and_identity() {
    let bare = reply(argv(&[]));
    for flag in ["-h", "--help"] {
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
        "winter workspace",
        "winter hub",
        "winter runner",
        "enable-legacy-winter",
        "--winter=PATH",
        "winter init",
        "--verbose",
    ] {
        assert!(text.contains(advertised), "missing {advertised}: {text}");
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

mod selection {
    use super::*;

    const ROLES: [Role; 3] = [Role::Workspace, Role::Hub, Role::Runner];
    const CWD: &str = "/srv/deployment/app";
    const USER: &str = "/xdg/winter/config.toml";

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
    use std::collections::BTreeMap;
    use std::fs;
    use winter_platform::{HostFiles, dispatch_failure_reply, run_dispatch};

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

    /// Every entry under `dir`, with the content of each file.
    fn snapshot(dir: &Path) -> BTreeMap<PathBuf, Option<Vec<u8>>> {
        let mut entries = BTreeMap::new();
        for entry in fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                entries.extend(snapshot(&path));
                entries.insert(path, None);
            } else {
                let content = fs::read(&path).unwrap();
                entries.insert(path, Some(content));
            }
        }
        entries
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
            let reply = dispatch_failure_reply(dispatch(role, &env, &files, &mut process));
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
            let reply = dispatch_failure_reply(error);
            assert_eq!(reply.exit_code, 126);
            assert!(reply.stdout.is_empty());
            let text = String::from_utf8(reply.stderr).unwrap();
            let rc = root.join("work/app/.winterrc");
            let prefix = format!("winter: cannot run runner 1.1.0 (from {}): ", rc.display());
            assert!(text.starts_with(&prefix), "{text}");
        }

        assert_eq!(snapshot(root), before);
    }
}

mod install {
    use super::*;
    use winter_platform::{
        InstallError, InstallFailure, InstallOutcome, InstallReport, InstallScope, Release,
        ReleaseSource, RoleResult, SourceError, Version, VersionCache, run_install,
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
