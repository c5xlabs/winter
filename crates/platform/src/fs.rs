//! The read-only filesystem port and its host adapter.

use std::io;
use std::path::{Path, PathBuf};

/// What a path names once symlinks are followed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PathKind {
    File,
    Directory,
    Other,
}

/// Port: looks up and reads files without changing them.
///
/// I/O errors are returned unchanged. Only [`io::ErrorKind::NotFound`] means a path is absent.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no production caller is wired yet")
)]
pub(crate) trait FileSystem {
    fn kind(&self, path: &Path) -> io::Result<PathKind>;
    /// The whole content of the file at `path`.
    fn read(&self, path: &Path) -> io::Result<Vec<u8>>;
    /// The absolute path with every symlink, `.` and `..` resolved.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
}

/// Adapter over the host filesystem.
#[cfg_attr(
    not(test),
    expect(dead_code, reason = "no production caller is wired yet")
)]
#[derive(Debug, Default)]
pub(crate) struct HostFileSystem;

impl FileSystem for HostFileSystem {
    fn kind(&self, path: &Path) -> io::Result<PathKind> {
        let metadata = std::fs::metadata(path)?;
        Ok(if metadata.is_file() {
            PathKind::File
        } else if metadata.is_dir() {
            PathKind::Directory
        } else {
            PathKind::Other
        })
    }

    fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
        std::fs::read(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }
}

/// An in-memory filesystem that controls every path up to `/`. It has no symlinks.
#[cfg(test)]
pub(crate) mod fake {
    use std::collections::BTreeMap;
    use std::path::Component;

    use super::*;

    enum Entry {
        File(Vec<u8>),
        Directory,
    }

    #[derive(Default)]
    pub(crate) struct FakeFileSystem {
        entries: BTreeMap<PathBuf, Entry>,
        lookup_errors: BTreeMap<PathBuf, io::ErrorKind>,
        read_errors: BTreeMap<PathBuf, io::ErrorKind>,
    }

    fn normalize(path: &Path) -> PathBuf {
        let mut normal = PathBuf::new();
        for component in path.components() {
            match component {
                Component::CurDir => {}
                Component::ParentDir => {
                    normal.pop();
                }
                other => normal.push(other),
            }
        }
        normal
    }

    impl FakeFileSystem {
        /// Adds a directory and its ancestors.
        pub(crate) fn dir(&mut self, path: impl AsRef<Path>) -> &mut Self {
            for ancestor in normalize(path.as_ref()).ancestors() {
                self.entries
                    .insert(ancestor.to_path_buf(), Entry::Directory);
            }
            self
        }

        /// Adds or replaces a file, creating its ancestors.
        pub(crate) fn file(
            &mut self,
            path: impl AsRef<Path>,
            content: impl AsRef<[u8]>,
        ) -> &mut Self {
            let path = normalize(path.as_ref());
            if let Some(parent) = path.parent() {
                self.dir(parent);
            }
            self.entries
                .insert(path, Entry::File(content.as_ref().to_vec()));
            self
        }

        pub(crate) fn remove(&mut self, path: impl AsRef<Path>) -> &mut Self {
            self.entries.remove(&normalize(path.as_ref()));
            self
        }

        pub(crate) fn fail_lookup(
            &mut self,
            path: impl AsRef<Path>,
            kind: io::ErrorKind,
        ) -> &mut Self {
            self.lookup_errors.insert(normalize(path.as_ref()), kind);
            self
        }

        pub(crate) fn fail_read(
            &mut self,
            path: impl AsRef<Path>,
            kind: io::ErrorKind,
        ) -> &mut Self {
            self.read_errors.insert(normalize(path.as_ref()), kind);
            self
        }

        fn lookup(&self, path: &Path) -> io::Result<&Entry> {
            let path = normalize(path);
            if let Some(kind) = self.lookup_errors.get(&path) {
                return Err((*kind).into());
            }
            if let Some(entry) = self.entries.get(&path) {
                return Ok(entry);
            }
            let below_file = path
                .ancestors()
                .skip(1)
                .any(|ancestor| matches!(self.entries.get(ancestor), Some(Entry::File(_))));
            Err(if below_file {
                io::ErrorKind::NotADirectory.into()
            } else {
                io::ErrorKind::NotFound.into()
            })
        }
    }

    impl FileSystem for FakeFileSystem {
        fn kind(&self, path: &Path) -> io::Result<PathKind> {
            Ok(match self.lookup(path)? {
                Entry::File(_) => PathKind::File,
                Entry::Directory => PathKind::Directory,
            })
        }

        fn read(&self, path: &Path) -> io::Result<Vec<u8>> {
            if let Some(kind) = self.read_errors.get(&normalize(path)) {
                return Err((*kind).into());
            }
            match self.lookup(path)? {
                Entry::File(content) => Ok(content.clone()),
                Entry::Directory => Err(io::ErrorKind::IsADirectory.into()),
            }
        }

        fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
            self.lookup(path)?;
            Ok(normalize(path))
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs::{self, Permissions};
    use std::os::unix::fs::{PermissionsExt, symlink};

    use super::fake::FakeFileSystem;
    use super::*;

    fn kind_of(result: io::Result<impl std::fmt::Debug>) -> io::ErrorKind {
        result.unwrap_err().kind()
    }

    #[test]
    fn host_follows_symlinks_and_reads_whole_files() {
        let tree = tempfile::tempdir().unwrap();
        let root = fs::canonicalize(tree.path()).unwrap();
        fs::create_dir(root.join("dir")).unwrap();
        fs::write(root.join("dir/file"), b"a\0\xff").unwrap();
        symlink("dir/file", root.join("to-file")).unwrap();
        symlink("dir", root.join("to-dir")).unwrap();

        let host = HostFileSystem;
        assert_eq!(host.kind(&root.join("to-file")).unwrap(), PathKind::File);
        assert_eq!(
            host.kind(&root.join("to-dir")).unwrap(),
            PathKind::Directory
        );
        assert_eq!(host.kind(Path::new("/dev/null")).unwrap(), PathKind::Other);
        assert_eq!(host.read(&root.join("to-file")).unwrap(), b"a\0\xff");
        assert_eq!(
            host.canonicalize(&root.join("to-dir/./file")).unwrap(),
            root.join("dir/file")
        );
    }

    #[test]
    fn host_distinguishes_absent_from_other_failures() {
        let tree = tempfile::tempdir().unwrap();
        let file = tree.path().join("file");
        fs::write(&file, b"").unwrap();
        symlink("nowhere", tree.path().join("dangling")).unwrap();

        let host = HostFileSystem;
        for absent in ["missing", "missing/child", "dangling"] {
            let path = tree.path().join(absent);
            assert_eq!(kind_of(host.kind(&path)), io::ErrorKind::NotFound);
            assert_eq!(kind_of(host.read(&path)), io::ErrorKind::NotFound);
            assert_eq!(kind_of(host.canonicalize(&path)), io::ErrorKind::NotFound);
        }
        let below_file = file.join("child");
        assert_eq!(
            kind_of(host.kind(&below_file)),
            io::ErrorKind::NotADirectory
        );
        assert_eq!(
            kind_of(host.read(&below_file)),
            io::ErrorKind::NotADirectory
        );
        assert_eq!(
            kind_of(host.canonicalize(&below_file)),
            io::ErrorKind::NotADirectory
        );
    }

    #[test]
    fn fake_distinguishes_absent_from_below_a_file_as_the_host_does() {
        let mut fake = FakeFileSystem::default();
        fake.file("/root/file", "");
        for (path, expected) in [
            ("/root/missing", io::ErrorKind::NotFound),
            ("/root/missing/child", io::ErrorKind::NotFound),
            ("/root/file/child", io::ErrorKind::NotADirectory),
            ("/root/file/child/deeper", io::ErrorKind::NotADirectory),
        ] {
            let path = Path::new(path);
            assert_eq!(kind_of(fake.kind(path)), expected, "{path:?}");
            assert_eq!(kind_of(fake.read(path)), expected, "{path:?}");
            assert_eq!(kind_of(fake.canonicalize(path)), expected, "{path:?}");
        }
    }

    /// Restores a directory's mode on drop, so a failed assertion cannot leave it unremovable.
    struct Locked<'a>(&'a Path);

    impl<'a> Locked<'a> {
        fn new(dir: &'a Path) -> Self {
            fs::set_permissions(dir, Permissions::from_mode(0o000)).unwrap();
            Self(dir)
        }
    }

    impl Drop for Locked<'_> {
        fn drop(&mut self) {
            let _ = fs::set_permissions(self.0, Permissions::from_mode(0o700));
        }
    }

    #[test]
    fn host_reports_permission_denial_unchanged() {
        let tree = tempfile::tempdir().unwrap();
        let locked = tree.path().join("locked");
        fs::create_dir(&locked).unwrap();
        fs::write(locked.join("file"), b"").unwrap();
        let _restore = Locked::new(&locked);
        // A privileged user bypasses permissions, so there is nothing to observe.
        let denied = fs::metadata(locked.join("file")).is_err();
        if denied {
            let host = HostFileSystem;
            let path = locked.join("file");
            assert_eq!(kind_of(host.kind(&path)), io::ErrorKind::PermissionDenied);
            assert_eq!(kind_of(host.read(&path)), io::ErrorKind::PermissionDenied);
            assert_eq!(
                kind_of(host.canonicalize(&path)),
                io::ErrorKind::PermissionDenied
            );
        }
    }
}
