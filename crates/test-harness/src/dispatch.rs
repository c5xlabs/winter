//! Fixture trees for dispatch: cached component stand-ins, legacy workspaces with a stub `uv`,
//! the record a native stand-in reports, and the guard against selections above a fixture.

use std::ffi::OsString;
use std::fs::{self, Permissions};
use std::io;
use std::os::unix::ffi::{OsStrExt, OsStringExt};
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::process::Command;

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
    /// shell, leaves the environment as it is. A link is what a refusal case and a legacy
    /// entrypoint take.
    Link(&'a Path),
    /// The program at this path, copied in as an executable regular file, as a valid cache
    /// entry holds its program.
    Copy(&'a Path),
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
        StandIn::Copy(program) => copy_executable(program, &executable)?,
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

/// Copies `program` to `path` as an executable regular file. A child process does the writing:
/// a write descriptor of this process could be copied into another test's fork and make the
/// launcher's `execve` fail with `ETXTBSY`.
fn copy_executable(program: &Path, path: &Path) -> io::Result<()> {
    // `cp` writes through an existing link, into the program it names.
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let status = Command::new("/bin/cp").arg(program).arg(path).status()?;
    if !status.success() {
        return Err(io::Error::other(format!(
            "copying the stand-in failed: {status}"
        )));
    }
    fs::set_permissions(path, Permissions::from_mode(0o755))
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
        // The stub's own child writes the file, and no earlier link is written through.
        StandIn::Copy(program) => format!(
            "/bin/rm -f \"$UV_PROJECT_ENVIRONMENT/bin/winter\"\n/bin/cp -p {}",
            quoted(program)?
        ),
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

/// The inputs that select what a `winter-process-fixture` stand-in does, as environment
/// variables, and the lines it announces itself with. The launcher hands them on like any
/// other inherited variable, so none is a name of the launch contract.
pub struct Control;

impl Control {
    /// Program: a file that receives the [`Record`] in place of stdout.
    pub const REPORT: &str = "WINTER_FIXTURE_REPORT";
    /// Program: when set, copy stdin to stdout after reporting.
    pub const ECHO: &str = "WINTER_FIXTURE_ECHO";
    /// Program: bytes to write to stderr.
    pub const STDERR: &str = "WINTER_FIXTURE_STDERR";
    /// Program: the exit code.
    pub const EXIT: &str = "WINTER_FIXTURE_EXIT";
    /// Program: announce [`Control::HELD`], then wait until this file exists.
    pub const HOLD: &str = "WINTER_FIXTURE_HOLD";
    /// Component: when set, follow handoff version 1 instead of reporting.
    pub const HANDOFF: &str = "WINTER_FIXTURE_HANDOFF";
    /// `uv`: a file that receives its [`Record`].
    pub const UV_REPORT: &str = "WINTER_FIXTURE_UV_REPORT";
    /// `uv`: the entrypoint to leave: `none`, `unexecutable` (mode 0644) or `invalid` (no
    /// executable format); unset installs a recording stand-in.
    pub const UV_INSTALL: &str = "WINTER_FIXTURE_UV_INSTALL";
    /// `uv`: after installing, announce [`Control::UV_HELD`] and wait until this file exists.
    pub const UV_GATE: &str = "WINTER_FIXTURE_UV_GATE";
    /// `uv`: the exit code.
    pub const UV_EXIT: &str = "WINTER_FIXTURE_UV_EXIT";
    /// `uv`: when set, leave a directory where the success stamp is published.
    pub const UV_BLOCK_STAMP: &str = "WINTER_FIXTURE_UV_BLOCK_STAMP";
    /// `uv`: when set, ignore the signals the launcher forwards.
    pub const UV_IGNORE_SIGNALS: &str = "WINTER_FIXTURE_UV_IGNORE_SIGNALS";
    /// `uv`: a file that gains one line, the `--project` source, per run.
    pub const RUNS: &str = "RUNS";

    /// The stderr line of a held program.
    pub const HELD: &[u8] = b"fixture-held\n";
    /// The stderr line of a held `uv`.
    pub const UV_HELD: &[u8] = b"uv-held\n";
    /// The success stamp's name in a venv, as the launcher publishes it.
    pub const STAMP: &str = ".winter-sync-stamp";
    /// The file in a venv that names the source `uv` last synchronized it for.
    pub const SOURCE_MARKER: &str = ".fixture-source";
}

/// Links `bin/uv` to the `winter-process-fixture` binary, which then stands in for `uv` as the
/// [`Control`] variables say. It is one process and starts none.
pub fn write_linked_uv(bin: &Path, process_fixture: &Path) -> io::Result<()> {
    fs::create_dir_all(bin)?;
    let uv = bin.join("uv");
    match fs::remove_file(&uv) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    symlink(process_fixture, uv)
}

/// What a native stand-in was started with.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Record {
    pub pid: u32,
    /// The whole argument vector, `argv[0]` first.
    pub argv: Vec<OsString>,
    pub cwd: PathBuf,
    pub env: Vec<(OsString, OsString)>,
    /// The descriptors numbered 3 or higher that were open, by the file each one names.
    pub descriptors: Vec<Descriptor>,
    /// The source `$VIRTUAL_ENV` was last synchronized for, when it says.
    pub source: Option<PathBuf>,
}

/// An open descriptor and the identity of its file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Descriptor {
    pub number: i32,
    pub device: u64,
    pub inode: u64,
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
        for Descriptor {
            number,
            device,
            inode,
        } in &self.descriptors
        {
            field("fd", format!("{number}:{device}:{inode}").as_bytes());
        }
        if let Some(source) = &self.source {
            field("source", source.as_os_str().as_bytes());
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
                b"fd" => {
                    let mut parts = std::str::from_utf8(&value).ok()?.split(':');
                    record.descriptors.push(Descriptor {
                        number: parts.next()?.parse().ok()?,
                        device: parts.next()?.parse().ok()?,
                        inode: parts.next()?.parse().ok()?,
                    });
                    if parts.next().is_some() {
                        return None;
                    }
                }
                b"source" => record.source = Some(OsString::from_vec(value).into()),
                _ => return None,
            }
        }
        Some(record)
    }

    /// Whether a descriptor of 3 or higher names `file`.
    pub fn holds(&self, file: &Path) -> io::Result<bool> {
        let metadata = fs::metadata(file)?;
        Ok(self
            .descriptors
            .iter()
            .any(|open| open.device == metadata.dev() && open.inode == metadata.ino()))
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
            descriptors: vec![
                Descriptor {
                    number: 3,
                    device: u64::MAX,
                    inode: 7,
                },
                Descriptor {
                    number: 9,
                    device: 0,
                    inode: u64::MAX,
                },
            ],
            source: Some(OsString::from_vec(b"/src =\n\xff".to_vec()).into()),
        };
        let bytes = record.encode();
        assert_eq!(Record::decode(&bytes), Some(record));
        for noise in [&b"noise\n"[..], b"x"] {
            assert_eq!(Record::decode(&[noise, &bytes].concat()), None);
            assert_eq!(Record::decode(&[&bytes, noise].concat()), None);
        }
        assert_eq!(Record::decode(b"fd=3:1\0"), None);
        assert_eq!(Record::decode(b"fd=3:1:2:4\0"), None);
    }

    #[test]
    fn a_copied_entry_is_a_regular_executable_and_a_linked_one_a_symlink() {
        let tree = tempfile::tempdir().unwrap();
        let program = tree.path().join("program");
        write_script(&program, "echo ran").unwrap();
        fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();

        let linked = write_cached_component(tree.path(), "hub", "1", StandIn::Link(&program));
        assert!(fs::symlink_metadata(linked.unwrap()).unwrap().is_symlink());

        // Over the link, which leaves the program itself as it was.
        let copied = write_cached_component(tree.path(), "hub", "1", StandIn::Copy(&program));
        let copied = copied.unwrap();
        let meta = fs::symlink_metadata(&copied).unwrap();
        assert!(meta.is_file());
        assert_eq!(meta.permissions().mode() & 0o777, 0o755);
        let output = Command::new(&copied).output().unwrap();
        assert_eq!(output.stdout, b"ran\n");
        assert_eq!(fs::metadata(&program).unwrap().mode() & 0o777, 0o700);
    }

    #[test]
    fn a_stub_uv_installs_a_copy_over_an_earlier_link() {
        let tree = tempfile::tempdir().unwrap();
        let program = tree.path().join("program");
        write_script(&program, "echo ran").unwrap();
        let venv = tree.path().join("venv");
        fs::create_dir_all(venv.join("bin")).unwrap();
        let other = tree.path().join("other");
        fs::write(&other, "kept").unwrap();
        symlink(&other, venv.join("bin/winter")).unwrap();
        let bin = tree.path().join("bin");
        write_stub_uv(&bin, StandIn::Copy(&program), UvEnd::Success).unwrap();

        let status = Command::new(bin.join("uv"))
            .env("UV_PROJECT_ENVIRONMENT", &venv)
            .status()
            .unwrap();

        assert!(status.success());
        let installed = venv.join("bin/winter");
        assert!(fs::symlink_metadata(installed).unwrap().is_file());
        assert_eq!(fs::read_to_string(other).unwrap(), "kept");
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
