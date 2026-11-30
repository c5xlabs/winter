//! Dispatching a command to a versioned component: contracts, version resolution, the cached
//! component's manifest and the handoff to it.

use std::convert::Infallible;
use std::ffi::OsString;
use std::io;
use std::path::{Component, Path, PathBuf};

use crate::process::{ExecRequest, Process};
use crate::selection::{ConfigFiles, Search, Version};

/// The only handoff version this launcher supports.
pub(crate) const HANDOFF: u32 = 1;

/// Tells the component which command it was invoked as.
const INVOKED_AS: &str = "WINTER_INVOKED_AS";

/// A component the launcher dispatches to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    /// Group `workspace`, executable `winter-workspace`.
    Workspace,
    /// Group `hub`, executable `winter-hub`.
    Hub,
    /// Group `runner`, executable `winter-runner`.
    Runner,
}

impl Role {
    pub(crate) const ALL: [Self; 3] = [Self::Workspace, Self::Hub, Self::Runner];

    /// The command group, which is also the role's key in a `versions` table.
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Workspace => "workspace",
            Self::Hub => "hub",
            Self::Runner => "runner",
        }
    }
}

/// Where a version selection came from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelectionSource {
    /// The nearest `.winter/config.toml`; [`Role::Workspace`] only.
    Pin { file: PathBuf },
    /// The `.winterrc` that supplied this role's winning value.
    Directory { file: PathBuf },
    /// The user-selected default.
    UserDefault { file: PathBuf },
}

impl SelectionSource {
    pub(crate) fn file(&self) -> &Path {
        match self {
            Self::Pin { file } | Self::Directory { file } | Self::UserDefault { file } => file,
        }
    }
}

/// The version chosen for a role.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Selection {
    pub role: Role,
    pub version: Version,
    /// Carried into every dispatch diagnostic.
    pub source: SelectionSource,
}

/// A command to hand to a component.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchRequest {
    pub role: Role,
    /// Every token after the group, unchanged.
    pub args: Vec<OsString>,
}

/// The process inputs dispatch reads, captured by the caller.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DispatchEnv {
    pub cwd: PathBuf,
    pub config_home: PathBuf,
    pub cache_home: PathBuf,
    pub target: &'static str,
    /// The inherited environment with native keys and values.
    pub inherited: Vec<(OsString, OsString)>,
}

/// Why a dispatch could not hand off to its component.
#[derive(Debug, thiserror::Error)]
pub enum DispatchError {
    #[error("no version is selected for the {role:?} role")]
    NoSelection { role: Role, searched: Vec<PathBuf> },
    #[error("invalid configuration {}: {reason}", file.display())]
    InvalidConfig {
        /// The role being resolved, whichever key of the file is at fault.
        role: Role,
        file: PathBuf,
        reason: String,
    },
    #[error("the selected release is not cached at {}", dir.display())]
    NotCached { selection: Selection, dir: PathBuf },
    #[error("invalid component manifest {}: {reason}", file.display())]
    InvalidManifest {
        selection: Selection,
        file: PathBuf,
        reason: String,
    },
    #[error("unsupported handoff version {handoff}")]
    IncompatibleHandoff { selection: Selection, handoff: u32 },
    #[error("cannot replace the process with {}: {source}", executable.display())]
    Replacement {
        selection: Selection,
        executable: PathBuf,
        source: io::Error,
    },
}

/// Selects the exact version of `role`: for [`Role::Workspace`] the nearest pin, then the
/// merged ancestor `.winterrc` files, then the user default.
///
/// Reads only through `files`, from `env.cwd`, its ancestors and `env.config_home`.
pub fn resolve(
    role: Role,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
) -> Result<Selection, DispatchError> {
    let select = |version: Version, source: SelectionSource| Selection {
        role,
        version,
        source,
    };
    let mut search = Search::new(files, role);
    if role == Role::Workspace
        && let Some((version, file)) = search.pin(&env.cwd)?
    {
        return Ok(select(version, SelectionSource::Pin { file }));
    }
    if let Some((version, file)) = search.directory(&env.cwd)? {
        return Ok(select(version, SelectionSource::Directory { file }));
    }
    if let Some((version, file)) = search.user_default(&env.config_home)? {
        return Ok(select(version, SelectionSource::UserDefault { file }));
    }
    Err(DispatchError::NoSelection {
        role,
        searched: search.into_searched(),
    })
}

/// Builds the handoff to the cached component of `selection`, after validating its
/// `component.toml`.
///
/// The role comes from `selection`; only the arguments are taken from `req`. Reads that one
/// manifest through `files` and nothing else. The executable is not looked at: a missing or
/// unrunnable one fails the replacement.
pub fn prepare(
    selection: &Selection,
    req: DispatchRequest,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
) -> Result<ExecRequest, DispatchError> {
    let group = selection.role.name();
    let dir = env
        .cache_home
        .join("winter/versions")
        .join(group)
        .join(selection.version.as_str())
        .join(env.target);
    let file = dir.join("component.toml");
    let invalid = |reason: String| DispatchError::InvalidManifest {
        selection: selection.clone(),
        file: file.clone(),
        reason,
    };
    let bytes = match files.read(&file) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            return Err(DispatchError::NotCached {
                selection: selection.clone(),
                dir,
            });
        }
        Err(error) => return Err(invalid(error.to_string())),
    };
    let text = String::from_utf8(bytes).map_err(|error| invalid(error.to_string()))?;
    let manifest: toml::Table =
        toml::from_str(&text).map_err(|error| invalid(error.to_string()))?;
    let string = |key: &str| {
        manifest
            .get(key)
            .and_then(toml::Value::as_str)
            .ok_or_else(|| invalid(format!("`{key}` must be a string")))
    };

    for (key, expected) in [
        ("role", group),
        ("version", selection.version.as_str()),
        ("target", env.target),
    ] {
        let found = string(key)?;
        if found != expected {
            return Err(invalid(format!(
                "`{key}` is {found:?}, expected {expected:?}"
            )));
        }
    }
    let handoff = manifest
        .get("handoff")
        .and_then(toml::Value::as_integer)
        .and_then(|handoff| u32::try_from(handoff).ok())
        .ok_or_else(|| invalid("`handoff` must be an unsigned 32-bit integer".to_owned()))?;
    if handoff != HANDOFF {
        return Err(DispatchError::IncompatibleHandoff {
            selection: selection.clone(),
            handoff,
        });
    }
    let declared = string("executable")?;
    let relative = contained(declared).ok_or_else(|| {
        invalid(format!(
            "`executable` {declared:?} is not a relative path inside the version directory"
        ))
    })?;

    let mut inherited = env.inherited.clone();
    inherited.retain(|(key, _)| key != INVOKED_AS);
    inherited.push((INVOKED_AS.into(), format!("winter {group}").into()));
    Ok(ExecRequest {
        executable: dir.join(relative),
        args: req.args,
        cwd: None,
        env: inherited,
        inherited_fds: Vec::new(),
    })
}

/// `path` normalized lexically, when it is relative, never climbs above its base and names
/// something strictly inside it.
fn contained(path: &str) -> Option<PathBuf> {
    let mut inside = PathBuf::new();
    for component in Path::new(path).components() {
        match component {
            Component::Normal(part) => inside.push(part),
            Component::CurDir => {}
            Component::ParentDir => {
                if !inside.pop() {
                    return None;
                }
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!inside.as_os_str().is_empty()).then_some(inside)
}

/// Resolves the version of `req.role`, prepares its cached component and replaces the process
/// with it. Returns only on failure.
pub fn run_dispatch(
    req: DispatchRequest,
    env: &DispatchEnv,
    files: &dyn ConfigFiles,
    process: &mut dyn Process,
) -> Result<Infallible, DispatchError> {
    let selection = resolve(req.role, env, files)?;
    let request = prepare(&selection, req, env, files)?;
    let executable = request.executable.clone();
    process
        .replace(request)
        .map_err(|source| DispatchError::Replacement {
            selection,
            executable,
            source,
        })
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;

    use super::*;

    const DIR: &str = "/cache/winter/versions/hub/1.2.3/test-target";

    /// Answers the one manifest path with a fixed result; every other path is not found.
    struct Manifest(Result<Vec<u8>, io::ErrorKind>);

    impl ConfigFiles for Manifest {
        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            if path != Path::new(DIR).join("component.toml") {
                return Err(io::ErrorKind::NotFound.into());
            }
            self.0.clone().map_err(io::Error::from)
        }
    }

    fn native(bytes: &[u8]) -> OsString {
        OsString::from_vec(bytes.to_vec())
    }

    fn env() -> DispatchEnv {
        DispatchEnv {
            cwd: "/work".into(),
            config_home: "/xdg".into(),
            cache_home: "/cache".into(),
            target: "test-target",
            inherited: vec![],
        }
    }

    fn selection() -> Selection {
        Selection {
            role: Role::Hub,
            version: Version::parse("1.2.3").unwrap(),
            source: SelectionSource::Directory {
                file: "/work/.winterrc".into(),
            },
        }
    }

    const FIELDS: [(&str, &str); 5] = [
        ("role", "\"hub\""),
        ("version", "\"1.2.3\""),
        ("target", "\"test-target\""),
        ("handoff", "1"),
        ("executable", "\"bin/winter-hub\""),
    ];

    /// A valid manifest with `key` replaced by `value`, or removed.
    fn manifest(key: &str, value: Option<&str>) -> String {
        FIELDS
            .iter()
            .filter_map(|&(field, valid)| {
                let value = if field == key { value? } else { valid };
                Some(format!("{field} = {value}\n"))
            })
            .collect()
    }

    fn prepared(content: Result<Vec<u8>, io::ErrorKind>) -> Result<ExecRequest, DispatchError> {
        let request = DispatchRequest {
            role: Role::Hub,
            args: vec![],
        };
        prepare(&selection(), request, &env(), &Manifest(content))
    }

    fn reason(content: Result<Vec<u8>, io::ErrorKind>) -> String {
        match prepared(content) {
            Err(DispatchError::InvalidManifest {
                selection: chosen,
                file,
                reason,
            }) => {
                assert_eq!(chosen, selection());
                assert_eq!(file, Path::new(DIR).join("component.toml"));
                reason
            }
            other => panic!("expected an invalid manifest, got {other:?}"),
        }
    }

    #[test]
    fn only_an_absent_manifest_means_not_cached() {
        match prepared(Err(io::ErrorKind::NotFound)) {
            Err(DispatchError::NotCached {
                selection: chosen,
                dir,
            }) => {
                assert_eq!(chosen, selection());
                assert_eq!(dir, Path::new(DIR));
            }
            other => panic!("expected not cached, got {other:?}"),
        }
        for kind in [
            io::ErrorKind::PermissionDenied,
            io::ErrorKind::IsADirectory,
            io::ErrorKind::NotADirectory,
        ] {
            reason(Err(kind));
        }
        assert!(reason(Ok(b"\xff".to_vec())).contains("utf-8"));
        assert!(reason(Ok(b"role = ".to_vec())).contains("TOML"));
    }

    #[test]
    fn identity_fields_must_be_matching_strings() {
        for (key, other) in [
            ("role", "\"runner\""),
            ("version", "\"1.2.4\""),
            ("target", "\"other-target\""),
        ] {
            for value in [None, Some("7"), Some(other)] {
                let reason = reason(Ok(manifest(key, value).into_bytes()));
                assert!(reason.contains(&format!("`{key}`")), "{reason}");
            }
        }
    }

    #[test]
    fn handoff_must_be_an_integer_and_only_one_is_supported() {
        for value in [
            None,
            Some("\"1\""),
            Some("1.0"),
            Some("-1"),
            Some("4294967296"),
        ] {
            let reason = reason(Ok(manifest("handoff", value).into_bytes()));
            assert!(reason.contains("`handoff`"), "{reason}");
        }
        for found in [0, 2, u32::MAX] {
            let content = manifest("handoff", Some(&found.to_string()));
            match prepared(Ok(content.into_bytes())) {
                Err(DispatchError::IncompatibleHandoff { handoff, .. }) => {
                    assert_eq!(handoff, found);
                }
                other => panic!("expected an incompatible handoff, got {other:?}"),
            }
        }
        // The handoff is judged before the executable, which a later handoff may redefine.
        let content =
            "role = \"hub\"\nversion = \"1.2.3\"\ntarget = \"test-target\"\nhandoff = 2\n";
        assert!(matches!(
            prepared(Ok(content.into())),
            Err(DispatchError::IncompatibleHandoff { handoff: 2, .. })
        ));
    }

    #[test]
    fn executable_is_normalized_and_stays_inside_the_version_directory() {
        for (declared, normalized) in [
            ("winter-hub", "winter-hub"),
            ("./bin/./winter-hub", "bin/winter-hub"),
            ("bin/../winter-hub", "winter-hub"),
            ("lib/x/../../bin/winter-hub", "bin/winter-hub"),
            ("..winter-hub", "..winter-hub"),
        ] {
            let content = manifest("executable", Some(&format!("\"{declared}\"")));
            let request = prepared(Ok(content.into_bytes())).unwrap();
            assert_eq!(request.executable, Path::new(DIR).join(normalized));
        }
        for declared in [
            "",
            ".",
            "..",
            "bin/..",
            "/usr/bin/winter-hub",
            "../winter-hub",
            "../test-target/winter-hub",
            "bin/../../winter-hub",
        ] {
            let content = manifest("executable", Some(&format!("\"{declared}\"")));
            let reason = reason(Ok(content.into_bytes()));
            assert!(reason.contains("`executable`"), "{reason}");
        }
        for value in [None, Some("1")] {
            let reason = reason(Ok(manifest("executable", value).into_bytes()));
            assert!(reason.contains("`executable`"), "{reason}");
        }
    }

    #[test]
    fn handoff_keeps_native_arguments_and_replaces_only_the_invocation_name() {
        let args = vec![native(b"--help"), native(b"a\xff"), native(b"")];
        let mut env = env();
        env.inherited = [
            (&b"K\xfc"[..], &b"\xfb"[..]),
            (b"WINTER_INVOKED_AS", b"stale"),
            (b"WINTER_INVOKED_AS_NOT", b"kept"),
            (b"winter_invoked_as", b"kept"),
            (b"WINTER_INVOKED_AS", b"also stale"),
            (b"PATH", b"/decoy"),
        ]
        .map(|(key, value)| (native(key), native(value)))
        .to_vec();
        // The selection alone names the role.
        let request = DispatchRequest {
            role: Role::Runner,
            args: args.clone(),
        };
        let files = Manifest(Ok(manifest("", None).into_bytes()));

        let exec = prepare(&selection(), request, &env, &files).unwrap();

        assert_eq!(exec.executable, Path::new(DIR).join("bin/winter-hub"));
        assert_eq!(exec.args, args);
        assert_eq!(exec.cwd, None);
        assert!(exec.inherited_fds.is_empty());
        let mut expected: Vec<_> = [0, 2, 3, 5].map(|i| env.inherited[i].clone()).to_vec();
        expected.push((INVOKED_AS.into(), "winter hub".into()));
        assert_eq!(exec.env, expected);
    }
}
