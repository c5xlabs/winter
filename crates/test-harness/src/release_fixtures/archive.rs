//! Release-layout archives for controlled installation tests; never production assets.
use lzma_rust2::{XzOptions, XzWriter};
use sha2::{Digest, Sha256};
use std::io::{self, Write};

/// One deliberate defect or bound-exceeding input in an otherwise valid archive.
#[derive(Debug, Clone, Copy)]
pub enum ArchiveVariant {
    Valid,
    AbsolutePath,
    ParentPath,
    Symlink,
    Hardlink,
    Device,
    Fifo,
    SecondRoot,
    PaxUser,
    PaxQuarantine,
    MissingDeclaration,
    MalformedDeclaration,
    UnsupportedHandoff,
    OutsideExecutable,
    MissingExecutable,
    Mode0644,
    Mode0655,
    DownloadedOver(usize),
    ExtractedOver(usize),
    DictionarySize(u32),
}

/// Asset names and bytes, ready for a fixture release source to serve.
pub struct FixtureArchive {
    pub name: String,
    pub archive: Vec<u8>,
    pub checksum_name: String,
    pub checksum: Vec<u8>,
}

/// Build a cargo-dist shaped component archive around caller-provided executable bytes.
pub fn build_fixture_archive(
    executable: &str,
    target: &str,
    bytes: &[u8],
    variant: ArchiveVariant,
) -> io::Result<FixtureArchive> {
    let root = format!("{executable}-{target}");
    let name = format!("{root}.tar.xz");
    let mut payload_size = match variant {
        ArchiveVariant::DownloadedOver(n) | ArchiveVariant::ExtractedOver(n) => n.saturating_add(1),
        _ => 0,
    };
    let archive = loop {
        let mut tar = tar::Builder::new(Vec::new());
        entry(
            &mut tar,
            &format!("{root}/"),
            tar::EntryType::Directory,
            0o755,
            b"",
            None,
        )?;
        let mode = match variant {
            ArchiveVariant::Mode0644 => 0o644,
            ArchiveVariant::Mode0655 => 0o655,
            _ => 0o755,
        };
        if !matches!(variant, ArchiveVariant::MissingExecutable) {
            if matches!(
                variant,
                ArchiveVariant::PaxUser | ArchiveVariant::PaxQuarantine
            ) {
                let key = if matches!(variant, ArchiveVariant::PaxUser) {
                    "SCHILY.xattr.user.fixture"
                } else {
                    "SCHILY.xattr.com.apple.quarantine"
                };
                tar.append_pax_extensions([(key, b"fixture".as_slice())])?;
            }
            entry(
                &mut tar,
                &format!("{root}/{executable}"),
                tar::EntryType::Regular,
                mode,
                bytes,
                None,
            )?;
        }
        entry(
            &mut tar,
            &format!("{root}/LICENSE"),
            tar::EntryType::Regular,
            0o644,
            b"fixture license\n",
            None,
        )?;
        entry(
            &mut tar,
            &format!("{root}/THIRD-PARTY-NOTICES.md"),
            tar::EntryType::Regular,
            0o644,
            b"fixture notices\n",
            None,
        )?;
        if !matches!(variant, ArchiveVariant::MissingDeclaration) {
            let declaration = match variant {
                ArchiveVariant::MalformedDeclaration => "not = [valid".to_string(),
                ArchiveVariant::UnsupportedHandoff => {
                    format!("handoff = 2\nexecutable = \"{executable}\"\n")
                }
                ArchiveVariant::OutsideExecutable => {
                    "handoff = 1\nexecutable = \"../outside\"\n".to_string()
                }
                _ => format!("handoff = 1\nexecutable = \"{executable}\"\n"),
            };
            entry(
                &mut tar,
                &format!("{root}/component.toml"),
                tar::EntryType::Regular,
                0o644,
                declaration.as_bytes(),
                None,
            )?;
        }
        let bad = match variant {
            ArchiveVariant::AbsolutePath => {
                Some(("/outside".to_string(), tar::EntryType::Regular, None))
            }
            ArchiveVariant::ParentPath => {
                Some((format!("{root}/../outside"), tar::EntryType::Regular, None))
            }
            ArchiveVariant::Symlink => Some((
                format!("{root}/link"),
                tar::EntryType::Symlink,
                Some("outside"),
            )),
            ArchiveVariant::Hardlink => Some((
                format!("{root}/link"),
                tar::EntryType::Link,
                Some("outside"),
            )),
            ArchiveVariant::Device => Some((format!("{root}/device"), tar::EntryType::Char, None)),
            ArchiveVariant::Fifo => Some((format!("{root}/fifo"), tar::EntryType::Fifo, None)),
            ArchiveVariant::SecondRoot => {
                Some(("other/file".to_string(), tar::EntryType::Regular, None))
            }
            _ => None,
        };
        if let Some((path, kind, link)) = bad {
            entry(&mut tar, &path, kind, 0o644, b"", link)?;
        }
        if payload_size > 0 {
            // Deterministic incompressible bytes, so a modest bound does not require huge fixtures.
            let mut state = 0x123456789abcdefu64;
            let padding: Vec<u8> = (0..payload_size)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 7;
                    state ^= state << 17;
                    state as u8
                })
                .collect();
            entry(
                &mut tar,
                &format!("{root}/padding"),
                tar::EntryType::Regular,
                0o644,
                &padding,
                None,
            )?;
        }
        let raw = tar.into_inner()?;
        let mut options = XzOptions::with_preset(0);
        if let ArchiveVariant::DictionarySize(size) = variant {
            options.lzma_options.dict_size = size;
        }
        let mut xz = XzWriter::new(Vec::new(), options)?;
        xz.write_all(&raw)?;
        let compressed = xz.finish()?;
        if let ArchiveVariant::DownloadedOver(limit) = variant {
            if compressed.len() <= limit {
                payload_size += limit - compressed.len() + 1024;
                continue;
            }
        }
        break compressed;
    };
    let checksum = format!("{:x}  {name}\n", Sha256::digest(&archive)).into_bytes();
    Ok(FixtureArchive {
        checksum_name: format!("{name}.sha256"),
        name,
        archive,
        checksum,
    })
}

fn entry(
    tar: &mut tar::Builder<Vec<u8>>,
    path: &str,
    kind: tar::EntryType,
    mode: u32,
    data: &[u8],
    link: Option<&str>,
) -> io::Result<()> {
    let mut header = tar::Header::new_gnu();
    // Raw header names intentionally admit absolute paths and parent components for negative tests.
    let name = path.as_bytes();
    if name.len() > 100 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "fixture archive entry path exceeds tar header capacity",
        ));
    }
    header.as_mut_bytes()[..name.len()].copy_from_slice(name);
    header.set_entry_type(kind);
    header.set_mode(mode);
    header.set_size(data.len() as u64);
    if let Some(link) = link {
        header.set_link_name(link)?;
    }
    header.set_cksum();
    tar.append(&header, data)
}

#[cfg(test)]
mod tests {
    use super::{ArchiveVariant as V, build_fixture_archive};
    use std::io::Read;
    use std::io::Write;
    use std::process::{Command, Stdio};

    #[test]
    fn oversized_caller_paths_return_invalid_input() {
        for (executable, target) in [
            ("x".repeat(101), "target".to_string()),
            ("winter-hub".to_string(), "t".repeat(101)),
        ] {
            let error = match build_fixture_archive(&executable, &target, b"", V::Valid) {
                Ok(_) => panic!("oversized path accepted"),
                Err(error) => error,
            };
            assert_eq!(error.kind(), std::io::ErrorKind::InvalidInput);
        }
    }

    fn fixture(v: V) -> super::super::FixtureArchive {
        build_fixture_archive("winter-hub", "test-target", b"executable bytes", v).unwrap()
    }
    fn decoded(data: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        lzma_rust2::XzReader::new(data, false)
            .read_to_end(&mut out)
            .unwrap();
        out
    }
    fn entries(v: V) -> Vec<(String, u8, u32, Vec<u8>)> {
        let data = decoded(&fixture(v).archive);
        let mut archive = tar::Archive::new(data.as_slice());
        archive
            .entries()
            .unwrap()
            .map(|item| {
                let mut e = item.unwrap();
                let path = String::from_utf8_lossy(&e.path_bytes()).into_owned();
                let kind = e.header().entry_type().as_byte();
                let mode = e.header().mode().unwrap();
                let mut body = Vec::new();
                e.read_to_end(&mut body).unwrap();
                (path, kind, mode, body)
            })
            .collect()
    }
    #[test]
    fn valid_host_tools_and_checksum() {
        let a = fixture(V::Valid);
        assert_eq!(a.name, "winter-hub-test-target.tar.xz");
        assert_eq!(a.checksum_name, format!("{}.sha256", a.name));
        let dir = crate::tempdir().unwrap();
        let path = dir.path().join(&a.name);
        std::fs::write(&path, &a.archive).unwrap();
        let sum = Command::new("sha256sum")
            .arg(&path)
            .output()
            .or_else(|error| {
                if error.kind() == std::io::ErrorKind::NotFound {
                    Command::new("shasum")
                        .arg("-a")
                        .arg("256")
                        .arg(&path)
                        .output()
                } else {
                    Err(error)
                }
            })
            .unwrap();
        assert!(sum.status.success());
        assert_eq!(&a.checksum[..64], &sum.stdout[..64]);
        let xz = Command::new("xz").arg("-dc").arg(&path).output().unwrap();
        assert!(xz.status.success());
        let mut tar = Command::new("tar")
            .args(["-tf", "-"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        tar.stdin.take().unwrap().write_all(&xz.stdout).unwrap();
        let output = tar.wait_with_output().unwrap();
        assert!(output.status.success());
        assert_eq!(
            String::from_utf8(output.stdout).unwrap(),
            "winter-hub-test-target/\nwinter-hub-test-target/winter-hub\nwinter-hub-test-target/LICENSE\nwinter-hub-test-target/THIRD-PARTY-NOTICES.md\nwinter-hub-test-target/component.toml\n"
        );
        let e = entries(V::Valid);
        assert_eq!(e[1].3, b"executable bytes");
        assert_eq!(e[1].2, 0o755);
        assert_eq!(e[2].3, b"fixture license\n");
        assert_eq!(e[3].3, b"fixture notices\n");
        assert_eq!(e[4].3, b"handoff = 1\nexecutable = \"winter-hub\"\n");
    }
    #[test]
    fn bad_headers_and_declarations() {
        for (variant, path, kind) in [
            (V::AbsolutePath, "/outside", b'0'),
            (V::ParentPath, "winter-hub-test-target/../outside", b'0'),
            (V::Symlink, "winter-hub-test-target/link", b'2'),
            (V::Hardlink, "winter-hub-test-target/link", b'1'),
            (V::Device, "winter-hub-test-target/device", b'3'),
            (V::Fifo, "winter-hub-test-target/fifo", b'6'),
            (V::SecondRoot, "other/file", b'0'),
        ] {
            assert!(
                entries(variant).iter().any(|e| e.0 == path && e.1 == kind),
                "{variant:?}"
            );
        }
        for (variant, expected) in [
            (V::MalformedDeclaration, "not = [valid"),
            (
                V::UnsupportedHandoff,
                "handoff = 2\nexecutable = \"winter-hub\"\n",
            ),
            (
                V::OutsideExecutable,
                "handoff = 1\nexecutable = \"../outside\"\n",
            ),
        ] {
            assert_eq!(
                entries(variant)
                    .iter()
                    .find(|e| e.0.ends_with("component.toml"))
                    .unwrap()
                    .3,
                expected.as_bytes()
            );
        }
        assert!(
            !entries(V::MissingDeclaration)
                .iter()
                .any(|e| e.0.ends_with("component.toml"))
        );
        assert!(
            !entries(V::MissingExecutable)
                .iter()
                .any(|e| e.0.ends_with("/winter-hub"))
        );
        for (v, mode) in [(V::Mode0644, 0o644), (V::Mode0655, 0o655)] {
            assert_eq!(entries(v)[1].2, mode);
        }
    }
    #[test]
    fn pax_and_bounds() {
        for (v, key) in [
            (V::PaxUser, "SCHILY.xattr.user.fixture"),
            (V::PaxQuarantine, "SCHILY.xattr.com.apple.quarantine"),
        ] {
            let data = decoded(&fixture(v).archive);
            let mut a = tar::Archive::new(data.as_slice());
            let mut all = a.entries().unwrap();
            all.next();
            let mut executable = all.next().unwrap().unwrap();
            let ext = executable
                .pax_extensions()
                .unwrap()
                .unwrap()
                .map(|e| e.unwrap().key().unwrap().to_string())
                .collect::<Vec<_>>();
            assert_eq!(ext, [key]);
        }
        assert!(fixture(V::DownloadedOver(8192)).archive.len() > 8192);
        assert!(decoded(&fixture(V::ExtractedOver(8192)).archive).len() > 8192);
        let a = fixture(V::DictionarySize(1 << 20));
        let dir = crate::tempdir().unwrap();
        let path = dir.path().join("a.xz");
        std::fs::write(&path, a.archive).unwrap();
        let output = Command::new("xz")
            .args(["--robot", "--list", "--verbose", "--verbose"])
            .arg(path)
            .output()
            .unwrap();
        assert!(output.status.success());
        let info = String::from_utf8(output.stdout).unwrap();
        assert!(info.contains("dict=1MiB"), "{info}");
    }
}
