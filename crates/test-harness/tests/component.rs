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
    control_reply, parse, resolve, usage_reply,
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

fn reply(args: Vec<OsString>) -> Reply {
    match parse(args, &ID) {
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
    assert_eq!(reply(vec![OsString::from_vec(vec![0xff])]), bare);
    for flag in ["-V", "--version"] {
        assert_eq!(
            parse(argv(&[flag]), &ID).unwrap(),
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

/// Records the request and fails like the OS does for an unrunnable file (`ENOEXEC`).
#[derive(Default)]
struct RecordingProcess {
    seen: Vec<ExecRequest>,
}

impl Process for RecordingProcess {
    fn replace(&mut self, request: ExecRequest) -> io::Result<Infallible> {
        self.seen.push(request);
        Err(io::Error::from_raw_os_error(libc::ENOEXEC))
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

mod selection {
    use super::*;

    const ROLES: [Role; 3] = [Role::Workspace, Role::Hub, Role::Runner];
    const CWD: &str = "/srv/deployment/app";
    const USER: &str = "/xdg/winter/config.toml";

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
            Err(DispatchError::InvalidConfig { file, reason }) => (file, reason),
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

#[cfg(feature = "dev-sample")]
mod sample {
    use super::*;
    use winter_platform::{LaunchError, SAMPLE_PATH_ENV, launch_failure_reply, run_sample};

    fn handoff(
        args: Vec<OsString>,
        path: Option<OsString>,
        process: &mut RecordingProcess,
    ) -> Result<Infallible, LaunchError> {
        let Request::Sample(request) = parse(args, &ID).unwrap() else {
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
