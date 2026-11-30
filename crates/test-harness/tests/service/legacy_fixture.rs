//! A tree both dispatch routes can launch from, with the `uv` stand-in and decoys on `PATH`.

use std::ffi::{OsStr, OsString};
use std::fs;
use std::path::PathBuf;
use std::time::Duration;

use winter_test_harness::{
    Control, Invocation, Record, RuntimeFixture, enable_legacy, write_legacy_source,
    write_linked_uv, write_script,
};

use super::{Inputs, isolated};

/// An enabled legacy workspace at the fixture's `cwd`.
pub(super) struct Legacy {
    pub(super) fixture: RuntimeFixture,
    pub(super) root: PathBuf,
    /// The workspace's own `tools/winter-cli`, which has its venv at `.venv`.
    pub(super) cli: PathBuf,
}

impl Legacy {
    pub(super) fn new(input: &Inputs) -> Self {
        let fixture = isolated();
        let root = fixture.path().join("cwd");
        let cli = write_legacy_source(&root).unwrap();
        enable_legacy(&root).unwrap();
        let bin = fixture.path().join("bin");
        write_linked_uv(&bin, &input.process_fixture).unwrap();
        // Neither a `winter` nor a shell on `PATH` has any business running.
        for name in ["winter", "sh"] {
            let marker = fixture.path().join(format!("tmp/decoy-{name}"));
            write_script(&bin.join(name), &format!(": > '{}'", marker.display())).unwrap();
        }
        Self { fixture, root, cli }
    }

    pub(super) fn path(&self, relative: &str) -> PathBuf {
        self.fixture.path().join(relative)
    }

    /// A launcher invocation from the workspace, recording `uv`'s runs.
    pub(super) fn call<S: AsRef<OsStr>>(&self, input: &Inputs, args: &[S]) -> Invocation {
        let mut call = self.fixture.invocation(&input.cli);
        call.args = args.iter().map(|a| a.as_ref().to_os_string()).collect();
        call.timeout = Duration::from_secs(20);
        set(&mut call, Control::RUNS, self.path("tmp/uv-runs"));
        call
    }

    /// The `--project` source of every `uv` run so far.
    pub(super) fn runs(&self) -> Vec<PathBuf> {
        match fs::read_to_string(self.path("tmp/uv-runs")) {
            Ok(runs) => runs.lines().map(Into::into).collect(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
            Err(error) => panic!("{error}"),
        }
    }

    pub(super) fn assert_no_decoy_ran(&self) {
        for name in ["winter", "sh"] {
            let marker = self.path(&format!("tmp/decoy-{name}"));
            assert!(!marker.exists(), "the decoy {name} ran");
        }
    }
}

pub(super) fn set(call: &mut Invocation, name: &str, value: impl Into<OsString>) {
    call.env.insert(name.into(), value.into());
}

/// The record a stand-in published at `file`.
pub(super) fn published(file: &std::path::Path) -> Record {
    Record::decode(&fs::read(file).unwrap()).expect("a whole record")
}
