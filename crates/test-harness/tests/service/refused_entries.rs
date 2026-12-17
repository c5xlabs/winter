//! Cache entries the shared entry check refuses, planted in a fixture cache.

use std::fs;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};

use winter_test_harness::{StandIn, write_cached_component};

/// What is wrong with a planted entry.
#[derive(Clone, Copy, Debug)]
pub(super) enum Refusal {
    LinkedEntry,
    LinkedExecutable,
    MissingExecutable,
    UnexecutableFile,
    NewerHandoff,
    ForeignManifest,
}

impl Refusal {
    pub(super) const ALL: [Self; 6] = [
        Self::LinkedEntry,
        Self::LinkedExecutable,
        Self::MissingExecutable,
        Self::UnexecutableFile,
        Self::NewerHandoff,
        Self::ForeignManifest,
    ];

    /// Caches `role` 1.0.0 under `cache_home` with this fault and returns its directory.
    /// `program` is what would run; what a link names is moved under `aside`.
    pub(super) fn plant(
        self,
        cache_home: &Path,
        aside: &Path,
        role: &str,
        program: &Path,
    ) -> PathBuf {
        let stand_in = match self {
            Self::LinkedExecutable => StandIn::Link(program),
            _ => StandIn::Copy(program),
        };
        let executable = write_cached_component(cache_home, role, "1.0.0", stand_in).unwrap();
        let entry = executable.parent().unwrap().parent().unwrap().to_owned();
        let manifest = entry.join("component.toml");
        let rewrite = |from: &str, to: &str| {
            let text = fs::read_to_string(&manifest).unwrap();
            assert!(text.contains(from));
            fs::write(&manifest, text.replace(from, to)).unwrap();
        };
        match self {
            Self::LinkedEntry => {
                fs::create_dir_all(aside).unwrap();
                let moved = aside.join("entry");
                fs::rename(&entry, &moved).unwrap();
                symlink(moved, &entry).unwrap();
            }
            Self::LinkedExecutable => {}
            Self::MissingExecutable => fs::remove_file(executable).unwrap(),
            Self::UnexecutableFile => {
                fs::set_permissions(executable, fs::Permissions::from_mode(0o644)).unwrap();
            }
            Self::NewerHandoff => rewrite("handoff = 1", "handoff = 2"),
            Self::ForeignManifest => rewrite("version = \"1.0.0\"", "version = \"9.9.9\""),
        }
        entry
    }

    /// What a diagnostic of this fault says.
    pub(super) fn cause(self) -> &'static str {
        match self {
            Self::LinkedEntry | Self::LinkedExecutable => "unsafe entry path",
            Self::MissingExecutable | Self::UnexecutableFile => "unusable executable",
            Self::NewerHandoff => "handoff",
            Self::ForeignManifest => "`version`",
        }
    }
}
