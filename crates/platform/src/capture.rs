//! What the caller's capture of host inputs must satisfy: the release access and the XDG
//! directories derived from one environment snapshot, and the reply for an input that cannot be
//! captured. Nothing here reads the process.

use std::ffi::{OsStr, OsString};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::path::PathBuf;

use crate::cli::Reply;
use crate::dispatch::Role;
use crate::versions::Management;

/// The directories modern dispatch and install read and write under, both absolute.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct XdgHomes {
    pub config_home: PathBuf,
    pub cache_home: PathBuf,
}

/// Why the inputs of a dispatch or an install could not be captured.
#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("cannot read the working directory: {0}")]
    WorkingDirectory(io::Error),
    #[error("HOME must be set to an absolute path because {variable} does not name one")]
    Home { variable: &'static str },
    #[error("the system clock is set before the Unix epoch")]
    Clock,
}

/// The variable that makes every invocation inheriting it offline.
pub const OFFLINE_VARIABLE: &str = "WINTER_OFFLINE";

/// Whether the launcher may contact a release source during one invocation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReleaseAccess {
    Online,
    /// No release client exists; a missing release is reported, never fetched.
    Offline,
}

/// [`OFFLINE_VARIABLE`] holds a value other than empty, `0` or `1`. The value is not kept.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid WINTER_OFFLINE; use 0 or 1")]
pub struct InvalidOffline;

/// Derives the release access of one invocation from its leading `--offline` flag and the
/// `inherited` environment.
///
/// The flag makes it offline without reading the variable, whatever its value. Otherwise
/// [`OFFLINE_VARIABLE`] set to exactly `1` makes it offline, and unset, empty or `0` leaves it
/// online; any other value is invalid.
pub fn release_access(
    flag: bool,
    inherited: &[(OsString, OsString)],
) -> Result<ReleaseAccess, InvalidOffline> {
    if flag {
        return Ok(ReleaseAccess::Offline);
    }
    let value = inherited
        .iter()
        .find(|(name, _)| name == OFFLINE_VARIABLE)
        .map(|(_, value)| value.as_bytes());
    match value {
        None | Some(b"" | b"0") => Ok(ReleaseAccess::Online),
        Some(b"1") => Ok(ReleaseAccess::Offline),
        Some(_) => Err(InvalidOffline),
    }
}

/// Renders the reply for an invalid offline setting, exit 2.
pub fn invalid_offline_reply(error: InvalidOffline) -> Reply {
    Reply {
        stdout: Vec::new(),
        stderr: format!("winter: {error}\n").into_bytes(),
        exit_code: 2,
    }
}

/// Derives the XDG directories from the `inherited` environment: an absolute `XDG_CONFIG_HOME`
/// or `XDG_CACHE_HOME` is used as it is; an unset, empty or relative one falls back to
/// `$HOME/.config` or `$HOME/.cache`. `HOME` is read only for a fallback.
pub fn xdg_homes(inherited: &[(OsString, OsString)]) -> Result<XdgHomes, CaptureError> {
    let absolute = |key: &str| {
        inherited
            .iter()
            .find(|(name, _)| name == key)
            .map(|(_, value)| PathBuf::from(value))
            .filter(|path| path.is_absolute())
    };
    let directory = |variable: &'static str, fallback: &str| match absolute(variable) {
        Some(path) => Ok(path),
        None => absolute("HOME")
            .map(|home| home.join(OsStr::new(fallback)))
            .ok_or(CaptureError::Home { variable }),
    };
    Ok(XdgHomes {
        config_home: directory("XDG_CONFIG_HOME", ".config")?,
        cache_home: directory("XDG_CACHE_HOME", ".cache")?,
    })
}

/// Renders the reply for a failed capture, exit 126. `role` names the component of a modern
/// dispatch; `None` is a legacy launch.
pub fn capture_failure_reply(role: Option<Role>, error: CaptureError) -> Reply {
    let subject = role.map_or("legacy workspace", Role::name);
    Reply {
        stdout: Vec::new(),
        stderr: format!("winter: cannot run {subject}: {error}\n").into_bytes(),
        exit_code: 126,
    }
}

/// Renders the reply for a failed capture of a management command, exit 126.
pub fn manage_capture_failure_reply(request: &Management, error: CaptureError) -> Reply {
    let subject = match request {
        Management::Uninstall(role, version) => {
            format!("uninstall {} {}", role.name(), version.as_str())
        }
        _ => match request.role() {
            Some(role) => format!("{} {}", request.action(), role.name()),
            None => request.action().to_owned(),
        },
    };
    Reply {
        stdout: Vec::new(),
        stderr: format!("winter: cannot {subject}: {error}\n").into_bytes(),
        exit_code: 126,
    }
}

/// Renders the reply for a failed capture of an install, exit 126.
pub fn install_capture_failure_reply(error: CaptureError) -> Reply {
    Reply {
        stdout: Vec::new(),
        stderr: format!("winter: cannot install: {error}\n").into_bytes(),
        exit_code: 126,
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::ffi::OsStringExt;
    use std::path::Path;

    use super::*;

    fn env(entries: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        entries
            .iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }

    fn homes(config: &str, cache: &str) -> XdgHomes {
        XdgHomes {
            config_home: config.into(),
            cache_home: cache.into(),
        }
    }

    fn missing(entries: &[(&str, &str)]) -> &'static str {
        match xdg_homes(&env(entries)) {
            Err(CaptureError::Home { variable }) => variable,
            other => panic!("expected a missing HOME, got {other:?}"),
        }
    }

    #[test]
    fn absolute_values_are_used_without_home() {
        let entries = [("XDG_CONFIG_HOME", "/c"), ("XDG_CACHE_HOME", "/k")];
        assert_eq!(xdg_homes(&env(&entries)).unwrap(), homes("/c", "/k"));
        let with_home = [entries[0], entries[1], ("HOME", "relative")];
        assert_eq!(xdg_homes(&env(&with_home)).unwrap(), homes("/c", "/k"));
    }

    #[test]
    fn unset_empty_and_relative_values_fall_back_to_home() {
        let expected = homes("/h/.config", "/h/.cache");
        for value in [None, Some(""), Some("rel/dir"), Some("./c")] {
            let mut entries = vec![("HOME", "/h")];
            if let Some(value) = value {
                entries.extend([("XDG_CONFIG_HOME", value), ("XDG_CACHE_HOME", value)]);
            }
            assert_eq!(xdg_homes(&env(&entries)).unwrap(), expected, "{value:?}");
        }
        // Each directory falls back on its own.
        let entries = [("HOME", "/h"), ("XDG_CACHE_HOME", "/k")];
        assert_eq!(
            xdg_homes(&env(&entries)).unwrap(),
            homes("/h/.config", "/k")
        );
    }

    #[test]
    fn a_fallback_needs_an_absolute_home() {
        for home in [None, Some(""), Some("rel/home")] {
            let mut entries: Vec<_> = home.map(|value| ("HOME", value)).into_iter().collect();
            assert_eq!(missing(&entries), "XDG_CONFIG_HOME", "{home:?}");
            entries.push(("XDG_CONFIG_HOME", "/c"));
            assert_eq!(missing(&entries), "XDG_CACHE_HOME", "{home:?}");
        }
    }

    #[test]
    fn native_bytes_survive() {
        let native = OsString::from_vec(b"/h\xff".to_vec());
        let derived = xdg_homes(&[("HOME".into(), native.clone())]).unwrap();
        assert_eq!(derived.config_home, Path::new(&native).join(".config"));
        assert_eq!(derived.cache_home, Path::new(&native).join(".cache"));
    }

    #[test]
    fn the_flag_makes_any_setting_offline_without_reading_it() {
        let native = OsString::from_vec(b"\xff".to_vec());
        for value in [
            None,
            Some(""),
            Some("0"),
            Some("1"),
            Some("yes"),
            Some(" 1"),
        ] {
            let entries = env(&value
                .map(|v| ("WINTER_OFFLINE", v))
                .into_iter()
                .collect::<Vec<_>>());
            assert_eq!(
                release_access(true, &entries),
                Ok(ReleaseAccess::Offline),
                "{value:?}"
            );
        }
        let entries = [("WINTER_OFFLINE".into(), native)];
        assert_eq!(release_access(true, &entries), Ok(ReleaseAccess::Offline));
    }

    #[test]
    fn the_variable_accepts_only_unset_empty_zero_and_one() {
        for (value, access) in [
            (None, Ok(ReleaseAccess::Online)),
            (Some(""), Ok(ReleaseAccess::Online)),
            (Some("0"), Ok(ReleaseAccess::Online)),
            (Some("1"), Ok(ReleaseAccess::Offline)),
            (Some("true"), Err(InvalidOffline)),
            (Some("01"), Err(InvalidOffline)),
            (Some("1 "), Err(InvalidOffline)),
            (Some("2"), Err(InvalidOffline)),
            (Some("no"), Err(InvalidOffline)),
        ] {
            let mut entries = vec![("HOME", "/h"), ("WINTER_OFFLINE_X", "bad")];
            entries.extend(value.map(|v| ("WINTER_OFFLINE", v)));
            assert_eq!(release_access(false, &env(&entries)), access, "{value:?}");
        }
        let native = [(
            "WINTER_OFFLINE".into(),
            OsString::from_vec(b"1\xff".to_vec()),
        )];
        assert_eq!(release_access(false, &native), Err(InvalidOffline));
    }

    #[test]
    fn an_invalid_offline_setting_names_the_accepted_values_and_exits_2() {
        let reply = invalid_offline_reply(InvalidOffline);
        assert!(reply.stdout.is_empty() && reply.exit_code == 2);
        assert_eq!(
            reply.stderr,
            b"winter: invalid WINTER_OFFLINE; use 0 or 1\n"
        );
    }

    #[test]
    fn a_management_capture_failure_names_its_action_and_role_and_exits_126() {
        let reply = manage_capture_failure_reply(
            &Management::Which(Role::Runner),
            CaptureError::WorkingDirectory(io::Error::other("gone-cause")),
        );
        assert!(reply.stdout.is_empty() && reply.exit_code == 126);
        assert_eq!(
            String::from_utf8(reply.stderr).unwrap(),
            "winter: cannot locate runner: cannot read the working directory: gone-cause\n"
        );
    }

    #[test]
    fn a_list_capture_failure_names_its_role_only_when_it_has_one() {
        for (role, want) in [
            (None, "winter: cannot list: "),
            (Some(Role::Hub), "winter: cannot list hub: "),
        ] {
            let request = Management::List {
                role,
                available: false,
            };
            let reply = manage_capture_failure_reply(
                &request,
                CaptureError::WorkingDirectory(io::Error::other("gone")),
            );
            assert_eq!(reply.exit_code, 126);
            assert!(String::from_utf8(reply.stderr).unwrap().starts_with(want));
        }
    }

    #[test]
    fn an_install_capture_failure_exits_126() {
        let reply = install_capture_failure_reply(CaptureError::Home {
            variable: "XDG_CACHE_HOME",
        });
        assert!(reply.stdout.is_empty() && reply.exit_code == 126);
        assert_eq!(
            String::from_utf8(reply.stderr).unwrap(),
            "winter: cannot install: HOME must be set to an absolute path because XDG_CACHE_HOME \
             does not name one\n"
        );
    }

    #[test]
    fn failures_name_their_route_and_exit_126() {
        let cases = [
            (
                Some(Role::Hub),
                CaptureError::Home {
                    variable: "XDG_CACHE_HOME",
                },
                "winter: cannot run hub: ",
                "XDG_CACHE_HOME",
            ),
            (
                Some(Role::Workspace),
                CaptureError::WorkingDirectory(io::Error::other("gone-cause")),
                "winter: cannot run workspace: ",
                "gone-cause",
            ),
            (
                None,
                CaptureError::Clock,
                "winter: cannot run legacy workspace: ",
                "clock",
            ),
        ];
        for (role, error, prefix, cause) in cases {
            let reply = capture_failure_reply(role, error);
            let text = String::from_utf8(reply.stderr).unwrap();
            assert!(reply.stdout.is_empty() && reply.exit_code == 126);
            assert!(text.starts_with(prefix) && text.contains(cause), "{text}");
            assert!(text.ends_with('\n') && text.lines().count() == 1, "{text}");
        }
    }
}
