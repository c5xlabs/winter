//! Test-only fault injection at the retirement commit boundary.
use super::*;
use std::cell::RefCell;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Point {
    BeforeRename,
    AfterRename,
    Cleanup,
}

enum Action {
    Fail(Point),
    Barrier(Point, PathBuf),
}

thread_local! {
    static ACTION: RefCell<Option<Action>> = const { RefCell::new(None) };
}

pub(super) fn at(point: Point) -> io::Result<()> {
    ACTION.with(|action| match &*action.borrow() {
        Some(Action::Fail(wanted)) if *wanted == point => Err(io::Error::other("injected failure")),
        Some(Action::Barrier(wanted, signal)) if *wanted == point => {
            use std::io::{Read, Write};
            let mut stream = std::os::unix::net::UnixStream::connect(signal)?;
            stream.set_read_timeout(Some(std::time::Duration::from_secs(30)))?;
            stream.write_all(b"R")?;
            let mut reply = [0];
            stream.read_exact(&mut reply)?;
            Err(io::Error::other("test barrier unexpectedly released"))
        }
        _ => Ok(()),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::{InstallOutcome, ReleaseSource, SourceError, VersionCache};
    use crate::test_gate::{leasing, spawning};
    use crate::{HostFiles, Version};
    use sha2::{Digest, Sha256};
    use std::fs;
    use std::io::{Read, Write};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{MetadataExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    use std::os::unix::process::ExitStatusExt;
    use std::process::{Child, Command, Stdio};
    use std::time::Duration;

    const HOME: &str = "WINTER_RETIREMENT_TEST_HOME";
    const BARRIER: &str = "WINTER_RETIREMENT_TEST_BARRIER";

    fn release() -> Release {
        Release {
            role: Role::Hub,
            version: Version::parse("1.2.3").unwrap(),
            target: "test-target",
        }
    }

    fn root(home: &Path) -> PathBuf {
        home.join("winter/versions/hub/1.2.3")
    }

    fn create_entry(home: &Path) {
        let entry = root(home).join("test-target");
        fs::create_dir_all(&entry).unwrap();
        fs::write(entry.join("data"), b"original").unwrap();
        fs::write(
            entry.join("component.toml"),
            b"role = \"hub\"\nversion = \"1.2.3\"\ntarget = \"test-target\"\nhandoff = 1\nexecutable = \"winter-hub\"\n",
        )
        .unwrap();
        fs::write(entry.join("winter-hub"), b"binary").unwrap();
        fs::set_permissions(entry.join("winter-hub"), fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn staged(home: &Path) -> Vec<PathBuf> {
        fs::read_dir(root(home))
            .unwrap()
            .map(|item| item.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .unwrap()
                    .to_string_lossy()
                    .starts_with(".staging-test-target-remove-")
            })
            .collect()
    }

    fn assert_original(entry: &Path) {
        assert_eq!(fs::read(entry.join("data")).unwrap(), b"original");
        assert_eq!(fs::read(entry.join("winter-hub")).unwrap(), b"binary");
        assert_ne!(
            fs::metadata(entry.join("winter-hub")).unwrap().mode() & 0o111,
            0
        );
        assert_eq!(
            fs::read(entry.join("component.toml")).unwrap(),
            b"role = \"hub\"\nversion = \"1.2.3\"\ntarget = \"test-target\"\nhandoff = 1\nexecutable = \"winter-hub\"\n"
        );
    }

    fn assert_boundary(home: &Path, boundary: &str) {
        let entry = root(home).join("test-target");
        let staged = staged(home);
        if boundary == "before" {
            assert_original(&entry);
            assert!(staged.is_empty());
        } else {
            assert!(!entry.exists());
            assert_eq!(staged.len(), 1);
            assert_original(&staged[0]);
        }
    }

    fn assert_locked(path: &Path) {
        let file = fs::File::open(path).unwrap();
        // SAFETY: file is an open descriptor; the nonblocking probe does not alter the holder.
        assert_eq!(
            unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) },
            -1
        );
        assert_eq!(io::Error::last_os_error().kind(), io::ErrorKind::WouldBlock);
    }

    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            ACTION.with(|action| *action.borrow_mut() = None);
        }
    }

    fn inject(action: Action) -> Reset {
        ACTION.with(|slot| *slot.borrow_mut() = Some(action));
        Reset
    }

    #[test]
    fn faults_preserve_commit_boundary_and_cleanup_pending() {
        let _gate = leasing();
        for point in [Point::BeforeRename, Point::AfterRename, Point::Cleanup] {
            let home = tempfile::tempdir().unwrap();
            let home_dir = home.path().canonicalize().unwrap();
            create_entry(home_dir.as_path());
            let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
            let mut guard = cache.begin(home_dir.as_path(), &release()).unwrap();
            let injection = inject(Action::Fail(point));
            let result = guard.detach();
            if point == Point::BeforeRename {
                assert!(matches!(result, Err(CacheError::Io(..))));
                assert_eq!(
                    fs::read(root(home_dir.as_path()).join("test-target/data")).unwrap(),
                    b"original"
                );
                assert!(staged(home_dir.as_path()).is_empty());
            } else {
                if point == Point::AfterRename {
                    assert!(matches!(result, Ok(Publication::CommittedWithWarning(..))));
                } else {
                    assert!(matches!(result, Ok(Publication::Committed)));
                }
                assert!(!root(home_dir.as_path()).join("test-target").exists());
                if point == Point::Cleanup {
                    assert!(matches!(
                        guard.finish().unwrap(),
                        Removed::CleanupPending(..)
                    ));
                    assert_eq!(staged(home_dir.as_path()).len(), 1);
                    drop(injection);
                    drop(cache.begin(home_dir.as_path(), &release()).unwrap());
                    assert!(staged(home_dir.as_path()).is_empty());
                    continue;
                }
            }
            drop(injection);
            drop(guard);
        }
    }

    #[test]
    fn interruption_child() {
        let Some(home) = std::env::var_os(HOME) else {
            return;
        };
        let point = match std::env::var(BARRIER).unwrap().as_str() {
            "before" => Point::BeforeRename,
            "after" => Point::AfterRename,
            _ => panic!("unknown barrier"),
        };
        let home = PathBuf::from(home);
        let _injection = inject(Action::Barrier(point, home.join("barrier")));
        let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
        let mut guard = cache.begin(&home, &release()).unwrap();
        guard.detach().unwrap();
        panic!("barrier was not reached");
    }

    struct OwnedChild(Child);
    impl Drop for OwnedChild {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    struct Source(Vec<u8>);
    impl ReleaseSource for Source {
        fn checksum(&self, _: &Release) -> Result<[u8; 32], SourceError> {
            Ok(Sha256::digest(&self.0).into())
        }
        fn download(&self, _: &Release, into: &mut dyn Write) -> Result<String, SourceError> {
            into.write_all(&self.0).unwrap();
            Ok("https://example.invalid/archive".into())
        }
    }

    fn source() -> Source {
        use lzma_rust2::{XzOptions, XzWriter};
        let mut tar =
            tar::Builder::new(XzWriter::new(Vec::new(), XzOptions::with_preset(0)).unwrap());
        for (name, mode, data) in [
            ("winter-hub-test-target/winter-hub", 0o755, &b"binary"[..]),
            (
                "winter-hub-test-target/component.toml",
                0o644,
                &b"role = \"hub\"\nversion = \"1.2.3\"\ntarget = \"test-target\"\nhandoff = 1\nexecutable = \"winter-hub\"\n"[..],
            ),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_path(name).unwrap();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_mode(mode);
            header.set_size(data.len() as u64);
            header.set_cksum();
            tar.append(&header, data).unwrap();
        }
        Source(tar.into_inner().unwrap().finish().unwrap())
    }

    #[test]
    fn killed_holder_is_recovered_by_fresh_begin_and_install() {
        let _gate = spawning();
        for boundary in ["before", "after"] {
            let home = tempfile::tempdir().unwrap();
            let home_dir = home.path().canonicalize().unwrap();
            create_entry(home_dir.as_path());
            let listener = UnixListener::bind(home_dir.join("barrier")).unwrap();
            listener.set_nonblocking(true).unwrap();
            let module = module_path!().split_once("::").unwrap().1;
            let child = Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    &format!("{module}::interruption_child"),
                    "--test-threads=1",
                ])
                .env_clear()
                .env(HOME, home_dir.as_path())
                .env(BARRIER, boundary)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            let mut child = OwnedChild(child);
            let deadline = Instant::now() + Duration::from_secs(15);
            let (mut stream, _) = loop {
                match listener.accept() {
                    Ok(connection) => break connection,
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                    Err(error) => panic!("barrier accept: {error}"),
                }
                assert!(
                    child.0.try_wait().unwrap().is_none(),
                    "child exited before barrier"
                );
                assert!(Instant::now() < deadline, "child did not reach barrier");
                std::thread::sleep(Duration::from_millis(10));
            };
            stream
                .set_read_timeout(Some(Duration::from_secs(15)))
                .unwrap();
            let mut ready = [0];
            stream.read_exact(&mut ready).unwrap();
            assert_eq!(&ready, b"R");
            assert!(child.0.try_wait().unwrap().is_none());
            assert_boundary(&home_dir, boundary);
            let entry = root(&home_dir).join("test-target");
            let lock = root(&home_dir).join("test-target.lock");
            let lock_inode = fs::metadata(&lock).unwrap().ino();
            assert_locked(&lock);
            if boundary == "before" {
                assert_locked(&entry);
            } else {
                assert_locked(&staged(&home_dir)[0]);
            }
            child.0.kill().unwrap();
            assert_eq!(child.0.wait().unwrap().signal(), Some(libc::SIGKILL));
            assert_boundary(&home_dir, boundary);
            let cache = HostVersionCache::new(&HostFiles, Limits::DEFAULT);
            let guard = cache.begin(home_dir.as_path(), &release()).unwrap();
            assert_locked(&lock);
            if boundary == "before" {
                assert_locked(&entry);
                assert_original(&entry);
            } else {
                assert!(!entry.exists());
            }
            assert!(staged(&home_dir).is_empty());
            assert_eq!(fs::metadata(&lock).unwrap().ino(), lock_inode);
            drop(guard);
            // A later install is distinct from the removal guard's recovery.
            if boundary == "before" {
                assert!(matches!(
                    cache
                        .install(&release(), home_dir.as_path(), &source())
                        .unwrap(),
                    InstallOutcome::AlreadyPresent
                ));
                assert_eq!(fs::read(entry.join("data")).unwrap(), b"original");
            } else {
                assert!(matches!(
                    cache
                        .install(&release(), home_dir.as_path(), &source())
                        .unwrap(),
                    InstallOutcome::Fetched { .. }
                ));
            }
            assert!(staged(home_dir.as_path()).is_empty());
            assert_eq!(fs::metadata(&lock).unwrap().ino(), lock_inode);
            drop(cache.begin(&home_dir, &release()).unwrap());
        }
    }
}
