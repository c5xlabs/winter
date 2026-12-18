//! Removal through the built launcher, with isolated selections and release endpoints.

use std::fs;
use std::os::unix::fs::symlink;

use winter_test_harness::{
    FixtureReleaseSource, HOST_TARGET, StandIn, Termination, invoke, online_invocation,
    write_cached_component,
};

use super::{inputs, isolated};

#[test]
fn symlinked_cache_home_removes_only_unprotected_target() {
    let input = inputs();
    let fixture = isolated();
    let root = fixture.path();
    let cache = root.join("cache");
    let linked_cache = root.join("linked-cache");
    symlink(&cache, &linked_cache).unwrap();

    let pin = root.join("cwd/.winter/config.toml");
    fs::create_dir_all(pin.parent().unwrap()).unwrap();
    let pin_bytes = b"[versions]\nworkspace = \"1.0.0\"\n";
    fs::write(&pin, pin_bytes).unwrap();
    let write = |version| {
        write_cached_component(
            &cache,
            "workspace",
            version,
            StandIn::Copy(&input.process_fixture),
        )
        .unwrap()
    };
    let protected = write("1.0.0");
    let removed = write("2.0.0");
    let sibling = cache.join("winter/versions/workspace/2.0.0/other-target/marker");
    fs::create_dir_all(sibling.parent().unwrap()).unwrap();
    fs::write(&sibling, b"sibling").unwrap();
    let protected_bytes = fs::read(&protected).unwrap();

    let call = |version: &str| {
        let mut call = fixture.invocation(&input.cli);
        call.args = ["uninstall", "workspace", version]
            .into_iter()
            .map(Into::into)
            .collect();
        call.env.insert(
            "XDG_CACHE_HOME".into(),
            linked_cache.clone().into_os_string(),
        );
        invoke(call).unwrap()
    };
    let refused = call("1.0.0");
    assert_eq!(refused.termination, Termination::Code(1));
    assert!(refused.stdout.is_empty());
    let stderr = String::from_utf8_lossy(&refused.stderr);
    assert!(
        stderr.contains("1.0.0") && stderr.contains(&pin.display().to_string()),
        "{stderr}"
    );
    assert_eq!(fs::read(&protected).unwrap(), protected_bytes);

    let result = call("2.0.0");
    assert_eq!(
        result.termination,
        Termination::Code(0),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    assert_eq!(result.stdout, b"workspace 2.0.0 removed\n");
    assert!(result.stderr.is_empty());
    assert!(!removed.parent().unwrap().exists());
    assert_eq!(fs::read(&protected).unwrap(), protected_bytes);
    assert_eq!(fs::read(&sibling).unwrap(), b"sibling");
    assert_eq!(fs::read(&pin).unwrap(), pin_bytes);
    assert!(
        fs::symlink_metadata(&linked_cache)
            .unwrap()
            .file_type()
            .is_symlink()
    );
}

#[test]
fn protected_and_unprotected_releases_are_handled_without_release_requests() {
    let input = inputs();
    for offline in [false, true] {
        for present in [false, true] {
            let fixture = isolated();
            let root = fixture.path();
            let source = FixtureReleaseSource::new().unwrap();
            let pin = root.join("cwd/.winter/config.toml");
            let default = root.join("config/winter/config.toml");
            fs::create_dir_all(pin.parent().unwrap()).unwrap();
            fs::create_dir_all(default.parent().unwrap()).unwrap();
            let pin_bytes = b"[versions]\nworkspace = \"1.0.0\"\n";
            let default_bytes = b"[versions]\nworkspace = \"2.0.0\"\n";
            fs::write(&pin, pin_bytes).unwrap();
            fs::write(&default, default_bytes).unwrap();

            let cache = root.join("cache");
            let write = |role, version| {
                write_cached_component(&cache, role, version, StandIn::Copy(&input.process_fixture))
                    .unwrap()
            };
            if present {
                write("workspace", "1.0.0");
                write("workspace", "2.0.0");
            }
            let removed = write("workspace", "3.0.0");
            let other_version = write("workspace", "4.0.0");
            let other_role = write("hub", "3.0.0");
            let other_target = cache.join("winter/versions/workspace/3.0.0/other-target/marker");
            fs::create_dir_all(other_target.parent().unwrap()).unwrap();
            fs::write(&other_target, b"other target").unwrap();
            let other_version_bytes = fs::read(&other_version).unwrap();
            let other_role_bytes = fs::read(&other_role).unwrap();

            let call = |version: &str| {
                let mut call = online_invocation(&fixture, &input.cli, &source, &[]);
                call.args = ["uninstall", "workspace", version]
                    .into_iter()
                    .map(Into::into)
                    .collect();
                if offline {
                    call.env.insert("WINTER_OFFLINE".into(), "1".into());
                }
                call.env.insert(
                    "WINTER_WORKSPACE_RELEASE_REPO".into(),
                    "example/fork".into(),
                );
                invoke(call).unwrap()
            };
            for (version, file) in [("1.0.0", &pin), ("2.0.0", &default)] {
                let result = call(version);
                let stderr = String::from_utf8_lossy(&result.stderr);
                assert_eq!(result.termination, Termination::Code(1), "{stderr}");
                assert!(result.stdout.is_empty());
                assert!(stderr.contains(version), "{stderr}");
                assert!(stderr.contains(&file.display().to_string()), "{stderr}");
                assert_eq!(
                    cache
                        .join("winter/versions/workspace")
                        .join(version)
                        .join(HOST_TARGET)
                        .exists(),
                    present
                );
            }
            for outcome in ["removed", "already-absent"] {
                let result = call("3.0.0");
                assert_eq!(
                    result.termination,
                    Termination::Code(0),
                    "{}",
                    String::from_utf8_lossy(&result.stderr)
                );
                assert_eq!(
                    result.stdout,
                    format!("workspace 3.0.0 {outcome}\n").as_bytes()
                );
                assert!(result.stderr.is_empty());
            }
            assert!(!removed.exists());
            assert_eq!(fs::read(&pin).unwrap(), pin_bytes);
            assert_eq!(fs::read(&default).unwrap(), default_bytes);
            assert_eq!(fs::read(&other_version).unwrap(), other_version_bytes);
            assert_eq!(fs::read(&other_role).unwrap(), other_role_bytes);
            assert_eq!(fs::read(&other_target).unwrap(), b"other target");
            assert!(!cache.join("winter/rehearsals").exists());
            assert!(source.requests().is_empty());
        }
    }
}
