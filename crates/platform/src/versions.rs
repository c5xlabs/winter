//! Version discovery, ordering and narrow local coordination ports.

use std::cmp::Ordering;
use std::io;
use std::path::{Path, PathBuf};

use crate::{ConfigFiles, DispatchError, Release, ReleaseSource, Role, SourceError, Version};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Wanted {
    Exact(Version),
    Latest,
}

pub enum Access<'a> {
    Offline,
    Online {
        catalog: &'a dyn ReleaseCatalog,
        source: &'a dyn ReleaseSource,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Published {
    pub version: Version,
    pub prerelease: bool,
}

pub trait ReleaseCatalog {
    fn releases(&self, role: Role, target: &'static str) -> Result<Vec<Published>, CatalogError>;
}

#[derive(Debug)]
pub struct CatalogError {
    pub repository: &'static str,
    pub page: u32,
    pub cause: CatalogFault,
}

#[derive(Debug)]
pub enum CatalogFault {
    Source(SourceError),
    RepositoryUnavailable,
    InvalidPage,
    Limit,
    ConflictingTag(Version),
}

#[derive(Debug)]
pub enum DiscoveryError {
    OfflineCatalog,
    NoStable,
    Catalog(CatalogError),
}

/// Compare exact versions without converting arbitrarily wide numeric identifiers to integers.
pub fn compare_versions(left: &Version, right: &Version) -> Ordering {
    fn numeric(a: &str, b: &str) -> Ordering {
        let a = a.trim_start_matches('0');
        let b = b.trim_start_matches('0');
        a.len().cmp(&b.len()).then_with(|| a.cmp(b))
    }
    let (lc, lp) = left
        .as_str()
        .split_once('-')
        .map_or((left.as_str(), None), |(c, p)| (c, Some(p)));
    let (rc, rp) = right
        .as_str()
        .split_once('-')
        .map_or((right.as_str(), None), |(c, p)| (c, Some(p)));
    let core = lc
        .split('.')
        .zip(rc.split('.'))
        .map(|(a, b)| numeric(a, b))
        .find(|o| *o != Ordering::Equal)
        .unwrap_or(Ordering::Equal);
    core.then_with(|| match (lp, rp) {
        (None, None) => Ordering::Equal,
        (None, Some(_)) => Ordering::Greater,
        (Some(_), None) => Ordering::Less,
        (Some(a), Some(b)) => {
            let mut a = a.split('.');
            let mut b = b.split('.');
            loop {
                match (a.next(), b.next()) {
                    (None, None) => break Ordering::Equal,
                    (None, Some(_)) => break Ordering::Less,
                    (Some(_), None) => break Ordering::Greater,
                    (Some(a), Some(b)) => {
                        let an = a.bytes().all(|x| x.is_ascii_digit());
                        let bn = b.bytes().all(|x| x.is_ascii_digit());
                        let order = match (an, bn) {
                            (true, true) => numeric(a, b),
                            (true, false) => Ordering::Less,
                            (false, true) => Ordering::Greater,
                            (false, false) => a.cmp(b),
                        };
                        if order != Ordering::Equal {
                            break order;
                        }
                    }
                }
            }
        }
    })
    .then_with(|| left.as_str().cmp(right.as_str()))
}

/// Sort inventory in descending version order, independent of input order.
pub fn sort_published(releases: &mut [Published]) {
    releases.sort_by(|a, b| {
        compare_versions(&b.version, &a.version).then_with(|| a.prerelease.cmp(&b.prerelease))
    });
}

/// Find the latest stable release, preserving discovery failures.
pub fn latest_stable(
    catalog: Option<&dyn ReleaseCatalog>,
    role: Role,
    target: &'static str,
) -> Result<Version, DiscoveryError> {
    catalog
        .ok_or(DiscoveryError::OfflineCatalog)?
        .releases(role, target)
        .map_err(DiscoveryError::Catalog)?
        .into_iter()
        .filter(|p| !p.prerelease && !p.version.as_str().contains('-'))
        .map(|p| p.version)
        .max_by(compare_versions)
        .ok_or(DiscoveryError::NoStable)
}

#[derive(Debug)]
pub enum Entry {
    Absent,
    Ready(PathBuf),
    Invalid(EntryFault),
}

#[derive(Debug)]
pub enum EntryFault {
    Manifest(String),
    Handoff(u32),
    Executable(PathBuf),
    UnsafePath(PathBuf),
}

#[derive(Debug)]
pub enum CacheError {
    Missing,
    Invalid(EntryFault),
    Changed,
    Busy(PathBuf),
    Io(PathBuf, io::Error),
}

pub trait CacheView {
    fn versions(
        &self,
        home: &Path,
        role: Role,
        target: &'static str,
    ) -> Result<Vec<Version>, CacheError>;
    fn inspect(&self, home: &Path, release: &Release) -> Result<Entry, CacheError>;
    fn hold(&self, home: &Path, release: &Release) -> Result<Box<dyn HeldEntry>, CacheError>;
}

/// A held entry keeps its adapter's operating-system handles alive until dropped.
pub trait HeldEntry {
    fn release(&self) -> &Release;
    fn executable(&self) -> &Path;
    fn manifest(&self) -> &dyn ConfigFiles;
}

pub trait Retirement {
    fn begin(&self, home: &Path, release: &Release) -> Result<Box<dyn Removal>, CacheError>;
}

pub trait Removal {
    fn detach(&mut self) -> Result<Publication, CacheError>;
    fn finish(self: Box<Self>) -> Result<Removed, CacheError>;
}

#[derive(Debug)]
pub enum Removed {
    Absent,
    Detached,
    CleanupPending(PathBuf, io::Error),
}

pub trait UserDefaults {
    fn lock(&self, config_home: &Path) -> Result<Box<dyn LockedDefaults>, DefaultError>;
}

pub trait LockedDefaults {
    fn read(&self) -> Result<Option<Vec<u8>>, DefaultError>;
    /// Errors are pre-commit failures; a post-commit sync failure is a publication warning.
    fn store(
        &mut self,
        role: Role,
        expected: Option<&Version>,
        next: Option<&Version>,
    ) -> Result<Publication, DefaultError>;
}

#[derive(Debug)]
pub enum DefaultError {
    Invalid(DispatchError),
    UnsafePath(PathBuf),
    Stale,
    Busy(PathBuf),
    Io(PathBuf, io::Error),
}

#[derive(Debug)]
pub enum Publication {
    Unchanged,
    Committed,
    CommittedWithWarning(PathBuf, io::Error),
}

#[cfg(test)]
mod tests {
    use super::*;

    fn version(s: &str) -> Version {
        Version::parse(s).unwrap()
    }
    fn row(s: &str, prerelease: bool) -> Published {
        Published {
            version: version(s),
            prerelease,
        }
    }

    #[test]
    fn ordering_is_total_and_permutation_invariant() {
        let ascending = [
            "1.9.0",
            "1.10.0-1",
            "1.10.0-02",
            "1.10.0-2",
            "1.10.0-a",
            "1.10.0-a.1",
            "1.10.0",
            "184467440737095516160.0.0",
        ];
        let mut rows: Vec<_> = ascending.iter().rev().map(|s| row(s, false)).collect();
        sort_published(&mut rows);
        let expected: Vec<_> = rows.iter().map(|r| r.version.as_str().to_owned()).collect();
        rows.reverse();
        sort_published(&mut rows);
        assert_eq!(
            expected,
            rows.iter()
                .map(|r| r.version.as_str().to_owned())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            expected,
            ascending
                .iter()
                .rev()
                .map(|s| s.to_string())
                .collect::<Vec<_>>()
        );
        assert_eq!(
            compare_versions(&version("1.0.0"), &version("1.0.0")),
            Ordering::Equal
        );
        assert!(compare_versions(&version("1.10.0"), &version("1.10.0-rc.1")).is_gt());
    }

    struct Catalog(Result<Vec<Published>, CatalogError>);
    impl ReleaseCatalog for Catalog {
        fn releases(&self, _: Role, _: &'static str) -> Result<Vec<Published>, CatalogError> {
            match &self.0 {
                Ok(rows) => Ok(rows.clone()),
                Err(_) => Err(CatalogError {
                    repository: "repo",
                    page: 1,
                    cause: CatalogFault::InvalidPage,
                }),
            }
        }
    }

    #[test]
    fn discovery_distinguishes_failure_empty_and_stable() {
        let role = Role::Workspace;
        assert!(matches!(
            latest_stable(None, role, "target"),
            Err(DiscoveryError::OfflineCatalog)
        ));
        let failed = Catalog(Err(CatalogError {
            repository: "repo",
            page: 1,
            cause: CatalogFault::InvalidPage,
        }));
        assert!(matches!(
            latest_stable(Some(&failed), role, "target"),
            Err(DiscoveryError::Catalog(_))
        ));
        let empty = Catalog(Ok(vec![row("9.0.0", true), row("8.0.0-rc.1", false)]));
        assert!(matches!(
            latest_stable(Some(&empty), role, "target"),
            Err(DiscoveryError::NoStable)
        ));
        let catalog = Catalog(Ok(vec![
            row("1.9.0", false),
            row("2.0.0", true),
            row("1.10.0", false),
        ]));
        let latest = latest_stable(Some(&catalog), role, "target").unwrap();
        assert_eq!(latest, version("1.10.0"));
        assert!(compare_versions(&version("1.11.0-rc.1"), &latest).is_gt());
    }
}
