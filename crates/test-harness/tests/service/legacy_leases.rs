//! Overlapping legacy launches: the venv lease and success stamp across real processes, the
//! lease's release when Python exits or is signalled, cancelled synchronization and what a
//! launch may write.
//!
//! A launcher whose replacement failed is only probed once it has exited, which frees the
//! lease by itself. That the failed replacement closes the descriptor is shown by
//! `process_adapter`'s `failed_replacement_closes_descriptors_and_never_falls_back_to_a_shell`.
//!
//! Every lease holder is a launched process held at a gate; this process takes no lock.

use std::collections::BTreeMap;
use std::ffi::{OsStr, OsString};
use std::fs::{self, OpenOptions};
use std::io;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use winter_test_harness::{
    Control, Invocation, Observation, Record, ReplyStream, Running, StandIn, Termination,
    TestSignal, invoke, start, write_cached_component, write_legacy_source,
};

use super::legacy_fixture::{Legacy, published, set};
use super::{Inputs, inputs};

const STAMP: &str = Control::STAMP;
const FAILURE: &str = "winter: cannot run legacy workspace: ";

/// The lease file beside a physical venv.
fn lease(venv: &Path) -> PathBuf {
    let mut file = venv.as_os_str().to_os_string();
    file.push(".winter-launch.lock");
    file.into()
}

/// The success stamp that records `source`.
fn stamp_of(source: &Path) -> Vec<u8> {
    let hex: String = source
        .as_os_str()
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("winter-sync-v1\n{hex}\n").into_bytes()
}

fn modified(path: &Path) -> SystemTime {
    fs::metadata(path).unwrap().modified().unwrap()
}

fn set_modified(path: &Path, to: SystemTime) {
    let file = OpenOptions::new().write(true).open(path).unwrap();
    file.set_modified(to).unwrap();
}

/// A source tree beside the workspace, its inputs older than any stamp.
struct Source {
    root: PathBuf,
    cli: PathBuf,
}

impl Source {
    fn new(tree: &Legacy, name: &str) -> Self {
        let root = tree.path("tmp").join(name);
        let cli = write_legacy_source(&root).unwrap();
        set_modified(
            &cli.join("pyproject.toml"),
            UNIX_EPOCH + Duration::from_secs(1_000_000),
        );
        Self { root, cli }
    }

    fn flag(&self) -> OsString {
        let mut flag = OsString::from("--winter=");
        flag.push(&self.root);
        flag
    }

    /// `winter ws` running this source in `venv`, reporting Python to `report`.
    fn launch(&self, tree: &Legacy, input: &Inputs, venv: &Path, report: &Path) -> Invocation {
        let mut call = tree.call(input, &[self.flag().as_os_str(), OsStr::new("ws")]);
        set(&mut call, "UV_PROJECT_ENVIRONMENT", venv);
        set(&mut call, Control::REPORT, report);
        call
    }
}

/// `winter ws` from the workspace's own source, reporting Python to `report`.
fn own(tree: &Legacy, input: &Inputs, report: &Path) -> Invocation {
    let mut call = tree.call(input, &["ws"]);
    set(&mut call, Control::REPORT, report);
    call
}

fn text(observed: &Observation) -> String {
    String::from_utf8_lossy(&observed.stderr).into_owned()
}

/// Runs a launch that must reach Python, and returns what Python received.
fn reaches_python(call: Invocation) -> Record {
    let report = PathBuf::from(&call.env[OsStr::new(Control::REPORT)]);
    let observed = invoke(call).unwrap();
    assert_eq!(
        observed.termination,
        Termination::Code(0),
        "{}",
        text(&observed)
    );
    assert!(observed.survivors.is_empty());
    let record = published(&report);
    assert_eq!(record.pid, observed.spawned_pid);
    record
}

/// Checks a finished launch the launcher itself ended, with no Python.
fn assert_stopped(observed: &Observation, code: i32, report: &Path) {
    let text = text(observed);
    assert_eq!(observed.termination, Termination::Code(code), "{text}");
    assert!(observed.stdout.is_empty(), "{text}");
    assert!(observed.survivors.is_empty());
    assert!(text.contains(FAILURE), "{text}");
    assert!(!report.exists(), "Python ran: {text}");
}

fn assert_busy(observed: &Observation, report: &Path) {
    assert_stopped(observed, 1, report);
    let text = text(observed);
    assert!(text.contains("is in use or changed during setup"), "{text}");
}

fn busy(call: Invocation) {
    let report = PathBuf::from(&call.env[OsStr::new(Control::REPORT)]);
    assert_busy(&invoke(call).unwrap(), &report);
}

/// A launch held at a gate, either in Python or in the synchronizer.
struct Held {
    running: Running,
    gate: PathBuf,
}

impl Held {
    fn start(mut call: Invocation, control: &str, marker: &[u8], gate: PathBuf) -> Self {
        set(&mut call, control, &gate);
        let mut running = start(call).unwrap();
        running.wait_for(ReplyStream::Stderr, marker).unwrap();
        Self { running, gate }
    }

    fn python(call: Invocation, gate: PathBuf) -> Self {
        Self::start(call, Control::HOLD, Control::HELD, gate)
    }

    fn uv(call: Invocation, gate: PathBuf) -> Self {
        Self::start(call, Control::UV_GATE, Control::UV_HELD, gate)
    }

    fn release(self) -> Observation {
        fs::write(&self.gate, "").unwrap();
        self.running.finish().unwrap()
    }
}

/// What a tree holds: each entry's mode, content or link target and, for a file, when it was
/// modified.
fn snapshot(root: &Path) -> BTreeMap<PathBuf, (u32, Vec<u8>, Option<SystemTime>)> {
    fn walk(
        root: &Path,
        dir: &Path,
        entries: &mut BTreeMap<PathBuf, (u32, Vec<u8>, Option<SystemTime>)>,
    ) -> io::Result<()> {
        for entry in fs::read_dir(dir)? {
            let path = entry?.path();
            let metadata = fs::symlink_metadata(&path)?;
            let (content, time) = if metadata.is_symlink() {
                (
                    fs::read_link(&path)?.into_os_string().into_encoded_bytes(),
                    None,
                )
            } else if metadata.is_file() {
                (fs::read(&path)?, Some(metadata.modified()?))
            } else {
                (Vec::new(), None)
            };
            let name = path.strip_prefix(root).map_err(io::Error::other)?;
            let mode = metadata.permissions().mode();
            entries.insert(name.to_path_buf(), (mode, content, time));
            if metadata.is_dir() {
                walk(root, &path, entries)?;
            }
        }
        Ok(())
    }
    let mut entries = BTreeMap::new();
    walk(root, root, &mut entries).unwrap();
    entries
}

#[test]
fn warm_launches_share_the_venv_and_a_stale_one_is_busy() {
    let input = inputs();
    let tree = Legacy::new(&input);
    reaches_python(own(&tree, &input, &tree.path("tmp/first")));

    let held: Vec<Held> = ["one", "two"]
        .into_iter()
        .map(|name| {
            let report = tree.path(&format!("tmp/{name}"));
            let call = own(&tree, &input, &report);
            Held::python(call, tree.path(&format!("tmp/release-{name}")))
        })
        .collect();
    // An input newer than the stamp makes the venv stale under both of them.
    set_modified(
        &tree.cli.join("pyproject.toml"),
        SystemTime::now() + Duration::from_secs(3600),
    );
    // The venv, its stamp and the lease file all sit under the CLI directory.
    let before = snapshot(&tree.cli);

    busy(own(&tree, &input, &tree.path("tmp/stale")));

    assert_eq!(snapshot(&tree.cli), before);
    assert_eq!(tree.runs().len(), 1);
    for held in held {
        let observed = held.release();
        assert_eq!(observed.termination, Termination::Code(0));
    }
    assert_ne!(
        published(&tree.path("tmp/one")).pid,
        published(&tree.path("tmp/two")).pid
    );
}

#[test]
fn cold_contenders_are_busy_while_one_launch_synchronizes() {
    let input = inputs();
    let tree = Legacy::new(&input);
    let venv = tree.cli.join(".venv");
    let owner_report = tree.path("tmp/owner");
    let owner = Held::uv(own(&tree, &input, &owner_report), tree.path("tmp/gate"));
    // The synchronizer has done all its writing, and the venv and lease file are under here.
    let before = snapshot(&tree.cli);

    let contenders: Vec<(Running, PathBuf)> = (0..4)
        .map(|number| {
            let report = tree.path(&format!("tmp/contender-{number}"));
            (start(own(&tree, &input, &report)).unwrap(), report)
        })
        .collect();
    // All of them finish while the synchronizer is still held.
    for (running, report) in contenders {
        assert_busy(&running.finish().unwrap(), &report);
    }
    assert_eq!(snapshot(&tree.cli), before);
    assert!(!owner.gate.exists());
    assert_eq!(owner.running.members().unwrap().len(), 2);
    assert_eq!(tree.runs().len(), 1);
    assert!(!venv.join(STAMP).exists());

    let observed = owner.release();

    assert_eq!(observed.termination, Termination::Code(0));
    assert!(observed.survivors.is_empty());
    assert_eq!(published(&owner_report).source, Some(tree.cli.clone()));
    assert_eq!(fs::read(venv.join(STAMP)).unwrap(), stamp_of(&tree.cli));
    reaches_python(own(&tree, &input, &tree.path("tmp/later")));
    assert_eq!(tree.runs().len(), 1);
}

#[test]
fn switching_sources_in_a_shared_venv_synchronizes_each_switch() {
    let input = inputs();
    let tree = Legacy::new(&input);
    let a = Source::new(&tree, "a");
    let b = Source::new(&tree, "b");
    let venv = tree.path("tmp/shared-venv");

    for (number, (source, runs)) in [(&a, 1), (&b, 2), (&a, 3), (&a, 3)].into_iter().enumerate() {
        // No input is newer than the stamp in place, so only the source's identity can
        // make the venv stale.
        if number > 0 {
            let stamped = modified(&venv.join(STAMP));
            for name in ["pyproject.toml", "uv.lock"] {
                let file = source.cli.join(name);
                assert!(!file.exists() || modified(&file) <= stamped, "{name}");
            }
        }
        let report = tree.path(&format!("tmp/report-{number}"));
        let record = reaches_python(source.launch(&tree, &input, &venv, &report));
        assert_eq!(tree.runs().len(), runs, "launch {number}");
        assert_eq!(tree.runs().last(), Some(&source.cli));
        assert_eq!(record.source.as_ref(), Some(&source.cli));
        assert_eq!(record.variable("VIRTUAL_ENV").unwrap(), venv.as_os_str());
        assert_eq!(fs::read(venv.join(STAMP)).unwrap(), stamp_of(&source.cli));
    }
}

#[test]
fn every_spelling_of_a_venv_is_one_lease() {
    let input = inputs();
    let tree = Legacy::new(&input);
    let a = Source::new(&tree, "a");
    let b = Source::new(&tree, "b");
    let venv = tree.path("tmp/relocated/venv");
    fs::create_dir_all(&venv).unwrap();
    let first = tree.path("tmp/alias-1");
    let second = tree.path("tmp/alias-2");
    symlink(&venv, &first).unwrap();
    symlink("relocated/venv", &second).unwrap();

    let report = tree.path("tmp/held");
    let held = Held::python(
        a.launch(&tree, &input, &first, &report),
        tree.path("tmp/release"),
    );
    let record = published(&report);
    assert_eq!(record.variable("VIRTUAL_ENV").unwrap(), venv.as_os_str());
    assert!(record.holds(&lease(&venv)).unwrap());
    assert!(!lease(&first).exists() && !lease(&second).exists());

    // The same source is warm through the other spelling, and another one cannot take over.
    reaches_python(a.launch(&tree, &input, &second, &tree.path("tmp/warm")));
    busy(b.launch(&tree, &input, &second, &tree.path("tmp/stale")));
    assert_eq!(tree.runs().len(), 1);

    assert_eq!(held.release().termination, Termination::Code(0));
    reaches_python(b.launch(&tree, &input, &second, &tree.path("tmp/after")));
    assert_eq!(tree.runs().len(), 2);
}

/// The launcher cannot be held between giving up the exclusive lease and taking the shared one
/// again, so this checks what must hold however a competing source lands. The window itself is
/// entered by the platform's `reacquiring_shared_detects_each_intervening_change`.
#[test]
fn a_competing_source_never_changes_what_a_launch_runs() {
    let input = inputs();
    let tree = Legacy::new(&input);
    let a = Source::new(&tree, "a");
    let b = Source::new(&tree, "b");
    let venv = tree.path("tmp/shared-venv");

    for round in 0..10 {
        // Nothing holds the venv between rounds.
        let _ = fs::remove_file(venv.join(STAMP));
        let reports = ["a", "b"].map(|name| tree.path(&format!("tmp/{name}-{round}")));
        let first = Held::uv(
            a.launch(&tree, &input, &venv, &reports[0]),
            tree.path(&format!("tmp/gate-{round}")),
        );
        let competing = start(b.launch(&tree, &input, &venv, &reports[1])).unwrap();
        let first = first.release();
        let competing = competing.finish().unwrap();

        // Whichever way they interleave, one of the two is left to run Python.
        assert!(
            [&first, &competing]
                .iter()
                .any(|observed| observed.termination == Termination::Code(0)),
            "{round}: {} {}",
            text(&first),
            text(&competing)
        );
        for (observed, report, source) in [
            (first, &reports[0], &a.cli),
            (competing, &reports[1], &b.cli),
        ] {
            if observed.termination == Termination::Code(0) {
                assert_eq!(published(report).source.as_ref(), Some(source), "{round}");
            } else {
                assert_busy(&observed, report);
            }
        }
    }
}

#[test]
fn the_shared_lease_lasts_as_long_as_python() {
    let input = inputs();
    for ending in [
        None,
        Some(TestSignal::Interrupt),
        Some(TestSignal::Terminate),
    ] {
        let tree = Legacy::new(&input);
        let other = Source::new(&tree, "other");
        let venv = tree.cli.join(".venv");
        let report = tree.path("tmp/held");
        let uv_report = tree.path("tmp/uv");
        let mut call = own(&tree, &input, &report);
        set(&mut call, Control::UV_REPORT, &uv_report);
        let mut held = Held::python(call, tree.path("tmp/release"));

        assert!(published(&report).holds(&lease(&venv)).unwrap());
        // The synchronizer ran under the exclusive lease without being handed it.
        assert!(!published(&uv_report).holds(&lease(&venv)).unwrap());
        busy(other.launch(&tree, &input, &venv, &tree.path("tmp/blocked")));
        assert_eq!(tree.runs().len(), 1);

        let (observed, expected) = match ending {
            None => (held.release(), Termination::Code(0)),
            Some(signal) => {
                held.running.signal(signal).unwrap();
                let number = match signal {
                    TestSignal::Interrupt => libc::SIGINT,
                    TestSignal::Terminate => libc::SIGTERM,
                    TestSignal::Kill => libc::SIGKILL,
                };
                (held.running.finish().unwrap(), Termination::Signal(number))
            }
        };
        assert_eq!(observed.termination, expected, "{ending:?}");
        assert!(observed.survivors.is_empty());

        reaches_python(other.launch(&tree, &input, &venv, &tree.path("tmp/after")));
        assert_eq!(tree.runs().len(), 2, "{ending:?}");
    }
}

#[test]
fn a_launch_whose_replacement_failed_leaves_the_lease_free() {
    let input = inputs();
    let tree = Legacy::new(&input);
    let other = Source::new(&tree, "other");
    let venv = tree.cli.join(".venv");
    let report = tree.path("tmp/never");
    // The first launch leaves a warm venv with an unusable entrypoint for the second.
    for _ in 0..2 {
        let mut call = own(&tree, &input, &report);
        set(&mut call, Control::UV_INSTALL, "invalid");
        assert_stopped(&invoke(call).unwrap(), 126, &report);
        assert_eq!(tree.runs().len(), 1);
    }

    reaches_python(other.launch(&tree, &input, &venv, &tree.path("tmp/after")));
    assert_eq!(tree.runs().len(), 2);
}

#[test]
fn a_cancelled_synchronization_leaves_nothing_warm() {
    let input = inputs();
    for (signal, number, ignored) in [
        (TestSignal::Interrupt, libc::SIGINT, false),
        (TestSignal::Terminate, libc::SIGTERM, false),
        // The synchronizer is killed once its grace has passed.
        (TestSignal::Terminate, libc::SIGTERM, true),
    ] {
        let tree = Legacy::new(&input);
        let a = Source::new(&tree, "a");
        let b = Source::new(&tree, "b");
        let venv = tree.path("tmp/venv");
        reaches_python(a.launch(&tree, &input, &venv, &tree.path("tmp/first")));
        assert_eq!(fs::read(venv.join(STAMP)).unwrap(), stamp_of(&a.cli));

        let report = tree.path("tmp/cancelled");
        let uv_report = tree.path("tmp/uv");
        let mut call = b.launch(&tree, &input, &venv, &report);
        set(&mut call, Control::UV_REPORT, &uv_report);
        if ignored {
            set(&mut call, Control::UV_IGNORE_SIGNALS, "1");
        }
        let mut held = Held::uv(call, tree.path("tmp/never"));
        // The synchronizer is in the group whose survivors are read below.
        let uv = published(&uv_report).pid;
        assert!(held.running.members().unwrap().contains(&uv));
        // The venv is partly another source's, and nothing says it is ready.
        assert_eq!(
            fs::read(venv.join(Control::SOURCE_MARKER)).unwrap(),
            b.cli.as_os_str().as_bytes()
        );
        assert!(!venv.join(STAMP).exists());

        held.running.signal(signal).unwrap();
        let observed = held.running.finish().unwrap();

        let text = text(&observed);
        assert_eq!(
            observed.termination,
            Termination::Signal(number),
            "{ignored}: {text}"
        );
        assert!(text.contains(FAILURE), "{text}");
        // So it did not outlive the launcher. That the launcher also reaped it cannot be seen
        // from here; the platform's synchronizer cases show that.
        assert!(observed.survivors.is_empty(), "{:?}", observed.survivors);
        assert!(!venv.join(STAMP).exists());
        assert!(!report.exists(), "Python ran");

        let record = reaches_python(a.launch(&tree, &input, &venv, &tree.path("tmp/retry")));
        assert_eq!(tree.runs().len(), 3, "the retry did not synchronize");
        assert_eq!(record.source, Some(a.cli));
    }
}

#[test]
fn a_failed_synchronization_or_publication_runs_no_python() {
    let input = inputs();
    for (control, value, code) in [
        (Control::UV_EXIT, "3", 3),
        (Control::UV_BLOCK_STAMP, "1", 126),
    ] {
        let tree = Legacy::new(&input);
        let a = Source::new(&tree, "a");
        let b = Source::new(&tree, "b");
        let venv = tree.path("tmp/venv");
        reaches_python(a.launch(&tree, &input, &venv, &tree.path("tmp/first")));

        let report = tree.path("tmp/failed");
        let mut call = b.launch(&tree, &input, &venv, &report);
        set(&mut call, control, value);
        assert_stopped(&invoke(call).unwrap(), code, &report);
        assert!(!venv.join(STAMP).is_file(), "{control}");
        let temporary: Vec<_> = fs::read_dir(&venv)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().starts_with(&format!("{STAMP}.")))
            .collect();
        assert!(temporary.is_empty(), "{temporary:?}");

        if control == Control::UV_BLOCK_STAMP {
            assert!(venv.join(STAMP).is_dir(), "the blocker is gone");
            // With it in place nothing is taken for warm either.
            assert_stopped(
                &invoke(b.launch(&tree, &input, &venv, &report)).unwrap(),
                126,
                &report,
            );
            fs::remove_dir(venv.join(STAMP)).unwrap();
        }
        let record = reaches_python(b.launch(&tree, &input, &venv, &tree.path("tmp/retry")));
        assert_eq!(tree.runs().len(), 3, "{control}");
        assert_eq!(record.source, Some(b.cli));
    }
}

const ANCESTOR_CONFIGS: [&str; 3] = [
    "enable-legacy-winter = true\n",
    "enable-legacy-winter = false\n",
    "enable-legacy-winter = [\n",
];

/// `winter ARGS... init` from `dir`, reporting Python to `report`.
fn init(tree: &Legacy, input: &Inputs, dir: &Path, args: &[&OsStr], report: &Path) -> Invocation {
    let mut all = args.to_vec();
    all.push(OsStr::new("init"));
    let mut call = tree.call(input, &all);
    call.cwd = dir.to_path_buf();
    set(&mut call, Control::REPORT, report);
    call
}

#[test]
fn init_takes_nothing_from_an_ancestor() {
    let input = inputs();
    for config in ANCESTOR_CONFIGS {
        let tree = Legacy::new(&input);
        let ancestor = tree.root.join(".winter/config.toml");
        fs::write(&ancestor, config).unwrap();
        let nested = tree.root.join("a/nested");
        fs::create_dir_all(&nested).unwrap();
        let report = tree.path("tmp/report");

        let observed = invoke(init(&tree, &input, &nested, &[], &report)).unwrap();

        assert_stopped(&observed, 1, &report);
        assert!(text(&observed).contains("missing legacy CLI directory"));
        assert!(!nested.join(".winter").exists() && tree.runs().is_empty());

        // With its own CLI directory the same place bootstraps, whatever is above.
        write_legacy_source(&nested).unwrap();
        reaches_python(init(&tree, &input, &nested, &[], &report));
        assert_eq!(fs::read(nested.join(".winter/config.toml")).unwrap(), b"");
        assert_eq!(fs::read(&ancestor).unwrap(), config.as_bytes());
        tree.assert_no_decoy_ran();
    }
}

#[test]
fn init_keeps_what_the_operator_wrote_and_grants_nothing() {
    let input = inputs();
    let tree = Legacy::new(&input);
    let missing = OsString::from(format!("--winter={}", tree.path("tmp/absent").display()));
    let other = Source::new(&tree, "other").flag();
    let kept = b"# operator\nenable-legacy-winter = false\nother = [\n";
    for existing in [None, Some(&kept[..])] {
        let name = if existing.is_some() { "kept" } else { "fresh" };
        let dir = tree.path("tmp").join(name);
        write_legacy_source(&dir).unwrap();
        let config = dir.join(".winter/config.toml");
        if let Some(content) = existing {
            fs::create_dir_all(config.parent().unwrap()).unwrap();
            fs::write(&config, content).unwrap();
        }
        let unchanged = || assert_eq!(fs::read(&config).ok().as_deref(), existing, "{name}");
        let report = tree.path(&format!("tmp/report-{name}"));

        // An unusable override stops before any effect.
        let runs = tree.runs().len();
        let call = init(&tree, &input, &dir, &[&missing], &report);
        assert_stopped(&invoke(call).unwrap(), 1, &report);
        unchanged();
        assert_eq!(tree.runs().len(), runs);

        // A failed synchronization writes no configuration, with or without an override.
        for args in [&[][..], &[other.as_os_str()]] {
            let mut call = init(&tree, &input, &dir, args, &report);
            set(&mut call, Control::UV_EXIT, "3");
            assert_stopped(&invoke(call).unwrap(), 3, &report);
            unchanged();
        }

        reaches_python(init(&tree, &input, &dir, &[], &report));
        assert_eq!(
            fs::read(&config).unwrap(),
            existing.unwrap_or_default(),
            "{name}"
        );
        if existing.is_none() {
            let report = tree.path("tmp/ordinary");
            let mut call = own(&tree, &input, &report);
            call.cwd = dir.clone();
            let observed = invoke(call).unwrap();
            assert_stopped(&observed, 2, &report);
            assert!(text(&observed).contains("enable-legacy-winter"));
        }
    }
    tree.assert_no_decoy_ran();
}

#[test]
fn a_stale_launch_writes_only_what_synchronization_owns() {
    let input = inputs();
    let tree = Legacy::new(&input);
    let source = Source::new(&tree, "selected");
    fs::write(tree.root.join(".winterrc"), "[versions]\nhub = \"1.0.0\"\n").unwrap();
    write_cached_component(
        &tree.path("cache"),
        "hub",
        "1.0.0",
        StandIn::Link(&input.process_fixture),
    )
    .unwrap();
    fs::write(tree.path("home/untouched"), "home").unwrap();
    let flag = source.flag();
    // No report and no run log: only the launch itself writes into the tree.
    let mut call = tree.call(&input, &[flag.as_os_str(), OsStr::new("ws")]);
    call.env.remove(OsStr::new(Control::RUNS));
    let before = snapshot(tree.fixture.path());

    let observed = invoke(call).unwrap();

    assert_eq!(
        observed.termination,
        Termination::Code(0),
        "{}",
        text(&observed)
    );
    assert!(Record::decode(&observed.stdout).is_some());
    let after = snapshot(tree.fixture.path());
    let changed: Vec<&PathBuf> = before
        .keys()
        .chain(after.keys())
        .filter(|path| before.get(*path) != after.get(*path))
        .collect();
    let cli = source.cli.strip_prefix(tree.fixture.path()).unwrap();
    let venv = cli.join(".venv");
    let allowed = [
        venv.clone(),
        lease(&venv),
        cli.join("uv.lock"),
        PathBuf::from("cache/uv"),
    ];
    for path in &changed {
        assert!(
            allowed.iter().any(|owned| path.starts_with(owned)),
            "{} changed",
            path.display()
        );
    }
    for owned in &allowed {
        assert!(
            changed.iter().any(|path| path.starts_with(owned)),
            "{} did not change",
            owned.display()
        );
    }
    tree.assert_no_decoy_ran();
}
