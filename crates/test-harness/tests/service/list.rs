//! `winter list` against the built launcher: the local inventory offline and online, and the
//! releases published for one role from the fixture collection.

use std::ffi::OsString;
use std::fs;
use std::path::Path;

use winter_test_harness::{
    CollectionPage, FIXTURE_CA, FixtureReleaseSource, HOST_TARGET, Invocation, Observation,
    OnlineInput, ReleaseRow, RequestKind, RuntimeFixture, SourceResponse, StandIn, Termination,
    invoke, online_invocation, write_cached_component,
};

use super::{Inputs, clean, inputs, isolated};

const FLEET: &str = "c5xlabs/winter-fleet";
const FORK: &str = "example/fleet-fork";

fn select(file: &Path, role: &str, version: &str) {
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(file, format!("[versions]\n{role} = \"{version}\"\n")).unwrap();
}

fn call(
    fixture: &RuntimeFixture,
    input: &Inputs,
    source: Option<&FixtureReleaseSource>,
    online: &[OnlineInput],
    args: &[&str],
) -> Invocation {
    let mut call = match source {
        Some(source) => online_invocation(fixture, &input.cli, source, online),
        None => {
            let mut call = fixture.invocation(&input.cli);
            call.env.insert("WINTER_OFFLINE".into(), "1".into());
            call
        }
    };
    call.args = args.iter().map(OsString::from).collect();
    call
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

fn succeeded(result: &Observation, stdout: &str) {
    assert_eq!(
        result.termination,
        Termination::Code(0),
        "{}",
        text(&result.stderr)
    );
    assert!(result.stderr.is_empty(), "{}", text(&result.stderr));
    assert_eq!(text(&result.stdout), stdout);
}

/// A Fleet release with both of its archives for this target.
fn hub(tag: &str) -> ReleaseRow {
    ReleaseRow::new(tag)
        .uploaded("winter-hub", HOST_TARGET)
        .uploaded("winter-runner", HOST_TARGET)
}

/// Every request was for the collection: no tag lookup and no asset.
fn only_collection(source: &FixtureReleaseSource) {
    for request in source.requests() {
        assert_eq!(request.kind, RequestKind::Collection, "{}", request.path);
    }
}

#[test]
fn a_named_local_listing_shows_only_its_role_offline_and_empty_roots_stay_empty() {
    let input = inputs();
    let fixture = isolated();
    let result = invoke(call(&fixture, &input, None, &[], &["list", "hub"])).unwrap();
    succeeded(&result, "hub - unselected\nhub none installed\n");
    clean(&fixture);

    let cache = fixture.path().join("cache");
    let process = StandIn::Copy(&input.process_fixture);
    write_cached_component(&cache, "hub", "1.10.0", process).unwrap();
    write_cached_component(&cache, "hub", "1.9.0", process).unwrap();
    write_cached_component(&cache, "runner", "1.0.0", process).unwrap();
    let rc = fixture.path().join("cwd/.winterrc");
    select(&rc, "hub", "1.9.0");
    let source = FixtureReleaseSource::new().unwrap();
    for online in [None, Some(&source)] {
        let result = invoke(call(&fixture, &input, online, &[], &["list", "hub"])).unwrap();
        succeeded(
            &result,
            &format!(
                "hub 1.10.0 installed\nhub 1.9.0 installed selected directory {}\n",
                rc.display()
            ),
        );
    }
    assert!(source.requests().is_empty());
    assert!(!fixture.path().join("config/winter").exists());
}

#[test]
fn the_available_listing_ignores_selections_annotates_installed_and_writes_nothing() {
    let input = inputs();
    let fixture = isolated();
    let source = FixtureReleaseSource::new().unwrap();
    let mut draft = hub("v3.0.0");
    draft.draft = true;
    let mut flagged = hub("v2.0.1");
    flagged.prerelease = true;
    source.set_collection(
        FLEET,
        vec![
            CollectionPage::rows(&[hub("v1.9.0"), draft, hub("v2.1.0-rc.1")]),
            CollectionPage::rows(&[hub("v2.0.0"), flagged, ReleaseRow::new("v9.0.0")]),
        ],
    );
    write_cached_component(
        &fixture.path().join("cache"),
        "hub",
        "2.0.0",
        StandIn::Copy(&input.process_fixture),
    )
    .unwrap();
    fs::write(
        fixture.path().join("cwd/.winterrc"),
        "[versions]\nhub = 2\n",
    )
    .unwrap();
    let config = fixture.path().join("config");
    let before = fs::read_dir(&config).unwrap().count();

    let available = ["list", "hub", "--available"];
    let result = invoke(call(&fixture, &input, Some(&source), &[], &available)).unwrap();

    succeeded(
        &result,
        "hub 2.1.0-rc.1 prerelease\nhub 2.0.1 prerelease\nhub 2.0.0 stable installed\n\
         hub 1.9.0 stable\n",
    );
    only_collection(&source);
    assert_eq!(source.requests().len(), 2);
    assert_eq!(fs::read_dir(&config).unwrap().count(), before);

    // The local listing does read the broken selection.
    let result = invoke(call(&fixture, &input, Some(&source), &[], &["list", "hub"])).unwrap();
    assert_eq!(result.termination, Termination::Code(1));
    assert!(text(&result.stderr).starts_with("winter: cannot list hub: invalid configuration"));

    // Offline discovery fails before any request.
    let requests = source.requests().len();
    let result = invoke(call(&fixture, &input, None, &[], &available)).unwrap();
    assert_eq!(result.termination, Termination::Code(1));
    assert!(result.stdout.is_empty());
    assert_eq!(
        text(&result.stderr),
        "winter: cannot list hub: release information requires online access; omit --offline \
         and unset WINTER_OFFLINE\n"
    );
    assert_eq!(source.requests().len(), requests);
}

#[test]
fn an_empty_collection_is_not_a_later_page_failure() {
    let input = inputs();
    let fixture = isolated();
    let available = ["list", "runner", "--available"];

    let source = FixtureReleaseSource::new().unwrap();
    source.set_collection(FLEET, vec![CollectionPage::rows(&[])]);
    let result = invoke(call(&fixture, &input, Some(&source), &[], &available)).unwrap();
    succeeded(&result, "runner none available\n");

    let source = FixtureReleaseSource::new().unwrap();
    source.set_collection(
        FLEET,
        vec![
            CollectionPage::rows(&[
                ReleaseRow::new("v1.0.0").uploaded("winter-runner", HOST_TARGET)
            ]),
            CollectionPage::raw("not json"),
        ],
    );
    let result = invoke(call(&fixture, &input, Some(&source), &[], &available)).unwrap();
    assert_eq!(result.termination, Termination::Code(1));
    assert!(result.stdout.is_empty(), "{}", text(&result.stdout));
    assert_eq!(
        text(&result.stderr),
        format!("winter: cannot list runner: catalog {FLEET}, page 2: invalid catalog page\n")
    );
    only_collection(&source);
    clean(&fixture);
}

#[test]
fn a_fork_override_leaves_the_official_inventory_and_collection() {
    let input = inputs();
    let fixture = isolated();
    let process = StandIn::Copy(&input.process_fixture);
    let base = fixture.path().join("cache");
    let rehearsal = base.join("winter/rehearsals").join(FORK);
    write_cached_component(&base, "hub", "1.0.0", process).unwrap();
    write_cached_component(&rehearsal, "hub", "1.1.0-fork", process).unwrap();
    let source = FixtureReleaseSource::new().unwrap();
    source.set_collection(FLEET, vec![CollectionPage::rows(&[hub("v1.0.0")])]);
    let fork = [OnlineInput::ReleaseRepo(winter_platform::Role::Hub, FORK)];

    let result = invoke(call(
        &fixture,
        &input,
        Some(&source),
        &fork,
        &["list", "hub"],
    ))
    .unwrap();
    succeeded(&result, "hub 1.0.0 installed\nhub - unselected\n");

    let at = |args: &[&str]| {
        let mut call = call(&fixture, &input, Some(&source), &fork, args);
        call.env
            .insert("XDG_CACHE_HOME".into(), rehearsal.clone().into());
        invoke(call).unwrap()
    };
    succeeded(
        &at(&["list", "hub"]),
        "hub 1.1.0-fork installed\nhub - unselected\n",
    );
    succeeded(&at(&["list", "hub", "--available"]), "hub 1.0.0 stable\n");
    let repositories: Vec<_> = source
        .requests()
        .into_iter()
        .map(|request| request.repository)
        .collect();
    assert_eq!(repositories, [Some(FLEET.to_owned())]);
}

#[test]
fn the_collection_needs_the_fixture_authority_and_a_rate_limit_hides_the_token() {
    let input = inputs();
    let fixture = isolated();
    let source = FixtureReleaseSource::new().unwrap();
    source.set_collection(FLEET, vec![CollectionPage::rows(&[hub("v1.0.0")])]);
    let ca = fixture.path().join("tmp/ca.pem");
    fs::write(&ca, FIXTURE_CA).unwrap();
    let https = source.https_base.clone();
    let available = ["list", "hub", "--available"];

    let trusted = [OnlineInput::Base(&https), OnlineInput::SslCertFile(&ca)];
    let result = invoke(call(&fixture, &input, Some(&source), &trusted, &available)).unwrap();
    succeeded(&result, "hub 1.0.0 stable\n");

    let untrusted = [OnlineInput::Base(&https)];
    let result = invoke(call(
        &fixture,
        &input,
        Some(&source),
        &untrusted,
        &available,
    ))
    .unwrap();
    assert_eq!(result.termination, Termination::Code(1));
    assert!(result.stdout.is_empty());
    let stderr = text(&result.stderr);
    assert!(
        stderr.starts_with(&format!(
            "winter: cannot list hub: catalog {FLEET}, page 1: release source: network failure \
             for https://127.0.0.1:"
        )),
        "{stderr}"
    );

    let source = FixtureReleaseSource::new().unwrap();
    source.set_collection(
        FLEET,
        vec![
            CollectionPage::rows(&[hub("v1.0.0")]),
            CollectionPage::rows(&[hub("v0.9.0")]),
        ],
    );
    source.set_responses(
        &FixtureReleaseSource::collection_path(FLEET, 2),
        vec![SourceResponse::RateLimit],
    );
    let secret = "token-value-never-shown";
    let token = [OnlineInput::Token(secret)];
    let result = invoke(call(&fixture, &input, Some(&source), &token, &available)).unwrap();
    assert_eq!(result.termination, Termination::Code(1));
    assert!(result.stdout.is_empty());
    let stderr = text(&result.stderr);
    assert!(
        stderr.starts_with(&format!(
            "winter: cannot list hub: catalog {FLEET}, page 2: "
        )),
        "{stderr}"
    );
    assert!(stderr.contains("GITHUB_TOKEN"), "{stderr}");
    assert!(!stderr.contains(secret), "{stderr}");
    only_collection(&source);
}
