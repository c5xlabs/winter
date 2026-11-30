//! Fixture trees for dispatch: cached component stand-ins, legacy workspaces with a stub `uv`,
//! the record a native stand-in reports, and the guard against selections above a fixture.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use crate::write_script;

/// The target this crate, and so the launcher built beside it, was compiled for.
pub const HOST_TARGET: &str = env!("WINTER_TARGET");

const PROJECT: &str =
    "[project]\nname = \"winter-cli\"\n[project.scripts]\nwinter = \"winter_cli.cli:cli\"\n";

/// What stands in for a launched program.
#[derive(Clone, Copy, Debug)]
pub enum StandIn<'a> {
    /// The program at this path, symlinked in under the stand-in's name. Linking the
    /// `winter-process-fixture` binary gives a stand-in that reports a [`Record`] and, unlike a
    /// shell, leaves the environment as it is.
    Link(&'a Path),
    /// A `/bin/sh` script with this body.
    Script(&'a str),
}

/// Caches a stand-in release of `role` (`workspace`, `hub` or `runner`) under `cache_home`,
/// with its `component.toml`, and returns the executable the manifest names.
pub fn write_cached_component(
    cache_home: &Path,
    role: &str,
    version: &str,
    stand_in: StandIn,
) -> io::Result<PathBuf> {
    let release = cache_home
        .join("winter/versions")
        .join(role)
        .join(version)
        .join(HOST_TARGET);
    let name = format!("bin/winter-{role}");
    let executable = release.join(&name);
    fs::create_dir_all(release.join("bin"))?;
    match stand_in {
        StandIn::Link(recorder) => symlink(recorder, &executable)?,
        StandIn::Script(body) => write_script(&executable, body)?,
    }
    fs::write(
        release.join("component.toml"),
        format!(
            "role = \"{role}\"\nversion = \"{version}\"\ntarget = \"{HOST_TARGET}\"\n\
             handoff = 1\nexecutable = \"{name}\"\n"
        ),
    )?;
    Ok(executable)
}

/// Writes a legacy source tree under `root` and returns its `tools/winter-cli`.
pub fn write_legacy_source(root: &Path) -> io::Result<PathBuf> {
    let cli = root.join("tools/winter-cli");
    fs::create_dir_all(cli.join("src/winter_cli"))?;
    fs::write(cli.join("pyproject.toml"), PROJECT)?;
    fs::write(cli.join("src/winter_cli/cli.py"), "")?;
    Ok(cli)
}

/// Writes `root/.winter/config.toml` permitting legacy commands.
pub fn enable_legacy(root: &Path) -> io::Result<()> {
    fs::create_dir_all(root.join(".winter"))?;
    fs::write(
        root.join(".winter/config.toml"),
        "enable-legacy-winter = true\n",
    )
}

/// How a stub `uv` ends once it has installed the entrypoint.
#[derive(Clone, Copy, Debug)]
pub enum UvEnd<'a> {
    /// It exits 0.
    Success,
    /// It kills itself with this signal, named as `kill` takes it, such as `TERM`.
    Signal(&'a str),
}

/// Writes `bin/uv`, a stub that appends `run` to `$RUNS` when that is set and installs
/// `entrypoint` as the synchronized environment's `bin/winter`, then ends as `end` says. A
/// failed step ends it first. It needs no `PATH`.
pub fn write_stub_uv(bin: &Path, entrypoint: StandIn, end: UvEnd) -> io::Result<()> {
    fs::create_dir_all(bin)?;
    let quoted = |path: &Path| match path.to_str() {
        Some(path) if !path.contains('\'') => Ok(format!("'{path}'")),
        _ => Err(io::Error::other("the fixture path cannot be quoted")),
    };
    let install = match entrypoint {
        StandIn::Link(recorder) => format!("/bin/ln -sf {}", quoted(recorder)?),
        StandIn::Script(body) => {
            let template = bin.join("entrypoint-template");
            fs::write(&template, format!("#!/bin/sh\n{body}\n"))?;
            fs::set_permissions(&template, Permissions::from_mode(0o755))?;
            // Copied by the stub's own child, so no descriptor of this process is writing
            // the file the launcher executes.
            format!("/bin/cp -p {}", quoted(&template)?)
        }
    };
    let end = match end {
        UvEnd::Success => String::new(),
        UvEnd::Signal(name) => format!("\nkill -{name} $$"),
    };
    write_script(
        &bin.join("uv"),
        &format!(
            "set -e\n\
             [ -z \"${{RUNS-}}\" ] || echo run >> \"$RUNS\"\n\
             /bin/mkdir -p \"$UV_PROJECT_ENVIRONMENT/bin\"\n\
             {install} \"$UV_PROJECT_ENVIRONMENT/bin/winter\"{end}"
        ),
    )
}

/// What a native stand-in was started with.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub pid: u32,
    /// The whole argument vector, `argv[0]` first.
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
}

impl Record {
    /// The bytes the stand-in writes: NUL-terminated `tag=value` fields, which no argument or
    /// environment entry can break.
    pub fn encode(&self) -> Vec<u8> {
        let mut bytes = Vec::new();
        let mut field = |tag: &str, value: &[u8]| {
            bytes.extend_from_slice(tag.as_bytes());
            bytes.push(b'=');
            bytes.extend_from_slice(value);
            bytes.push(0);
        };
        field("pid", self.pid.to_string().as_bytes());
        for argument in &self.argv {
            field("arg", argument.as_bytes());
        }
        field("cwd", self.cwd.as_os_str().as_bytes());
        for (key, value) in &self.env {
            field("env", &[key.as_bytes(), b"=", value.as_bytes()].concat());
        }
        bytes
    }

    /// Reads exactly what [`Record::encode`] writes; anything else, such as other output on
    /// the same stream, is `None`.
    pub fn decode(bytes: &[u8]) -> Option<Self> {
        let mut record = Self::default();
        let split = |bytes: &[u8]| {
            let at = bytes.iter().position(|byte| *byte == b'=')?;
            Some((bytes[..at].to_vec(), bytes[at + 1..].to_vec()))
        };
        for field in bytes.strip_suffix(b"\0")?.split(|byte| *byte == 0) {
            let (tag, value) = split(field)?;
            match tag.as_slice() {
                b"pid" => record.pid = std::str::from_utf8(&value).ok()?.parse().ok()?,
                b"arg" => record.argv.push(OsString::from_vec(value)),
                b"cwd" => record.cwd = OsString::from_vec(value).into(),
                b"env" => {
                    let (key, value) = split(&value)?;
                    record
                        .env
                        .push((OsString::from_vec(key), OsString::from_vec(value)));
                }
                _ => return None,
            }
        }
        Some(record)
    }

    /// The value of the one entry named `key`; `None` when absent or repeated.
    pub fn variable(&self, key: &str) -> Option<&OsString> {
        let mut found = self.env.iter().filter(|(name, _)| name == key);
        let (_, value) = found.next()?;
        found.next().is_none().then_some(value)
    }
}

/// Panics when a `.winterrc` or `.winter/config.toml` exists above `root`: a dispatch from
/// inside the fixture would read it.
pub fn assert_no_ancestor_selection(root: &Path) {
    for dir in root.ancestors().skip(1) {
        for name in [".winterrc", ".winter/config.toml"] {
            let file = dir.join(name);
            let absent = matches!(
                fs::symlink_metadata(&file),
                Err(error) if matches!(
                    error.kind(),
                    io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                )
            );
            assert!(
                absent,
                "{} is above the fixture tree; point BLIZZARD_TMPDIR or TMPDIR elsewhere",
                file.display()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn records_round_trip_and_reject_other_output() {
        let record = Record {
            pid: 42,
            argv: vec![
                "/a".into(),
                "".into(),
                OsString::from_vec(b"=\n\xff".to_vec()),
            ],
            cwd: "/work dir".into(),
            env: vec![("K".into(), "a=b".into()), ("E".into(), "".into())],
        };
        let bytes = record.encode();
        assert_eq!(Record::decode(&bytes), Some(record));
        for noise in [&b"noise\n"[..], b"x"] {
            assert_eq!(Record::decode(&[noise, &bytes].concat()), None);
            assert_eq!(Record::decode(&[&bytes, noise].concat()), None);
        }
    }

    #[test]
    fn a_selection_above_the_root_is_refused() {
        let tree = tempfile::tempdir().unwrap();
        let root = tree.path().join("a/b");
        fs::create_dir_all(&root).unwrap();
        // The fixture's own files are not above it.
        fs::write(root.join(".winterrc"), "").unwrap();
        assert_no_ancestor_selection(&root);
        fs::write(tree.path().join("a/.winterrc"), "").unwrap();
        assert!(std::panic::catch_unwind(|| assert_no_ancestor_selection(&root)).is_err());
    }
}
