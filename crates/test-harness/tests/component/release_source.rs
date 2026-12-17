//! `GitHubReleases` against the loopback fixture release source and `CONNECT` proxy, over
//! plain HTTP, with small limits.

use std::ffi::OsString;
use std::time::Duration;
use winter_platform::{
    Bound, GitHubReleases, InstallRequest, Limits, Release, ReleaseFork, ReleaseSource, Role,
    SourceError, Version,
};
use winter_test_harness::{
    FixtureConnectProxy, FixtureReleaseSource, OnlineInput, ProxyVariable, RecordedRequest,
    SourceResponse, online_environment,
};

const TARGET: &str = "x86_64-unknown-linux-musl";
const VERSION: &str = "1.9.2";
const FLEET: &str = "c5xlabs/winter-fleet";
const WORKSPACE: &str = "c5xlabs/winter-workspace";
const TOKEN: &str = "ghp_fixture_token_value";
const ARCHIVE: &[u8] = b"fixture archive bytes, deliberately not a real xz stream";
const SUM: &str = "00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ffAbCdEf12";

fn limits() -> Limits {
    Limits {
        archive: 100,
        connect: Duration::from_secs(2),
        stall: Duration::from_millis(300),
        ..Limits::DEFAULT
    }
}

fn release(role: Role) -> Release {
    Release {
        role,
        version: Version::parse(VERSION).unwrap(),
        target: TARGET,
    }
}

/// The launch's network variables, with [`TOKEN`] and `inputs`, all on loopback.
fn snapshot(source: &FixtureReleaseSource, inputs: &[OnlineInput]) -> Vec<(OsString, OsString)> {
    let inputs: Vec<_> = [OnlineInput::Token(TOKEN)]
        .into_iter()
        .chain(inputs.iter().copied())
        .collect();
    online_environment(source, &inputs)
}

/// [`snapshot`] with the values a refusal case needs in place of the fixture's, loopback or not.
fn refused(source: &FixtureReleaseSource, values: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
    let mut entries = snapshot(source, &[]);
    entries.retain(|(name, _)| !values.iter().any(|&(replaced, _)| name == replaced));
    entries.extend(
        values
            .iter()
            .map(|&(name, value)| (name.into(), value.into())),
    );
    entries
}

fn client(source: &FixtureReleaseSource) -> GitHubReleases {
    GitHubReleases::from_environment(&snapshot(source, &[]), "7.6.5-component", limits())
}

fn publish(source: &FixtureReleaseSource, repo: &str, executable: &str) {
    source.add_asset(
        repo,
        VERSION,
        executable,
        TARGET,
        ARCHIVE.to_vec(),
        format!("{SUM}  {executable}-{TARGET}.tar.xz\n").into_bytes(),
    );
}

fn archive_path(repo: &str, executable: &str) -> String {
    format!("/{repo}/releases/download/v{VERSION}/{executable}-{TARGET}.tar.xz")
}

fn lookup_path(repo: &str) -> String {
    format!("/repos/{repo}/releases/tags/v{VERSION}")
}

fn network(error: SourceError) -> (String, String, Option<Bound>) {
    match error {
        SourceError::Network { url, detail, bound } => (url, detail, bound),
        other => panic!("expected Network, got {other:?}"),
    }
}

fn header<'a>(request: &'a RecordedRequest, name: &str) -> Option<&'a str> {
    request
        .headers
        .iter()
        .find(|(key, _)| key == name)
        .map(|(_, value)| value.as_str())
}

fn fork(role: Role, repository: &str) -> ReleaseFork {
    let request = InstallRequest {
        release: Some((role, Version::parse(VERSION).unwrap())),
    };
    let variable = format!("WINTER_{}_RELEASE_REPO", role_name(role).to_uppercase());
    ReleaseFork::for_request(&request, &[(variable.into(), repository.into())])
        .unwrap()
        .unwrap()
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::Workspace => "workspace",
        Role::Hub => "hub",
        Role::Runner => "runner",
    }
}

#[test]
fn a_published_release_arrives_by_the_role_table_with_the_user_agent() {
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, "winter-hub");
    publish(&source, FLEET, "winter-runner");
    publish(&source, WORKSPACE, "winter-workspace");
    let client = client(&source);
    for (role, repo, executable) in [
        (Role::Hub, FLEET, "winter-hub"),
        (Role::Runner, FLEET, "winter-runner"),
        (Role::Workspace, WORKSPACE, "winter-workspace"),
    ] {
        let release = release(role);
        let sum = client.checksum(&release).unwrap();
        assert_eq!((sum[0], sum[30], sum[31]), (0x00, 0xef, 0x12));
        let mut bytes = Vec::new();
        let url = client.download(&release, &mut bytes).unwrap();
        assert_eq!(bytes, ARCHIVE);
        assert_eq!(
            url,
            format!("{}{}", source.http_base, archive_path(repo, executable))
        );
        assert_eq!(source.count(&archive_path(repo, executable)), 1);
        assert_eq!(
            source.count(&format!("{}.sha256", archive_path(repo, executable))),
            1
        );
    }
    let requests = source.requests();
    assert_eq!(requests.len(), 6, "no lookup for a present archive");
    for request in &requests {
        assert_eq!(
            header(request, "user-agent"),
            Some("winter/7.6.5-component")
        );
    }
}

#[test]
fn a_checksum_in_either_case_parses_and_a_malformed_or_oversized_one_does_not() {
    let source = FixtureReleaseSource::new().unwrap();
    let client = client(&source);
    let checksum_for = |source: &FixtureReleaseSource, body: Vec<u8>| {
        source.add_asset(FLEET, VERSION, "winter-hub", TARGET, ARCHIVE.to_vec(), body);
        client.checksum(&release(Role::Hub))
    };
    let upper = SUM.to_uppercase().into_bytes();
    let lower = SUM.to_lowercase().into_bytes();
    assert_eq!(
        checksum_for(&source, upper).unwrap(),
        checksum_for(&source, lower).unwrap()
    );
    for body in [
        b"too short".to_vec(),
        format!("{}z", &SUM[..63]).into_bytes(),
        vec![b'a'; 4097],
    ] {
        assert!(matches!(
            checksum_for(&source, body),
            Err(SourceError::MalformedChecksum { url }) if url.ends_with(".tar.xz.sha256")
        ));
    }
    // Exactly the cap is still read: the first 64 characters decide.
    let mut body = SUM.as_bytes().to_vec();
    body.resize(4096, b' ');
    assert!(checksum_for(&source, body).is_ok());
}

#[test]
fn a_stalled_body_and_an_oversized_archive_fail_with_their_bounds() {
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, "winter-hub");
    let client = client(&source);
    let path = archive_path(FLEET, "winter-hub");
    source.set_responses(&path, vec![SourceResponse::Stall(Duration::from_secs(3))]);
    let mut bytes = Vec::new();
    let (url, _, bound) = network(
        client
            .download(&release(Role::Hub), &mut bytes)
            .unwrap_err(),
    );
    assert_eq!(bound, Some(Bound::Stall));
    assert!(url.ends_with(&path));

    source.set_responses(
        &format!("{path}.sha256"),
        vec![SourceResponse::Stall(Duration::from_secs(3))],
    );
    let (_, _, bound) = network(client.checksum(&release(Role::Hub)).unwrap_err());
    assert_eq!(bound, Some(Bound::Stall));

    source.add_asset(
        FLEET,
        VERSION,
        "winter-hub",
        TARGET,
        vec![9; 101],
        SUM.into(),
    );
    let mut bytes = Vec::new();
    let (_, _, bound) = network(
        client
            .download(&release(Role::Hub), &mut bytes)
            .unwrap_err(),
    );
    assert_eq!(bound, Some(Bound::Size));
    assert!(bytes.len() <= 100);
    source.add_asset(
        FLEET,
        VERSION,
        "winter-hub",
        TARGET,
        vec![9; 100],
        SUM.into(),
    );
    let mut bytes = Vec::new();
    client.download(&release(Role::Hub), &mut bytes).unwrap();
    assert_eq!(bytes.len(), 100);
}

#[test]
fn a_missing_release_is_told_from_a_missing_target_by_the_lookup() {
    let source = FixtureReleaseSource::new().unwrap();
    let client = client(&source);
    assert!(matches!(
        client.checksum(&release(Role::Hub)),
        Err(SourceError::UnknownVersion { repository }) if repository == FLEET
    ));
    source.add_tag(FLEET, VERSION);
    assert!(matches!(
        client.download(&release(Role::Hub), &mut Vec::new()),
        Err(SourceError::NotPublishedForTarget { repository }) if repository == FLEET
    ));
    assert_eq!(source.count(&lookup_path(FLEET)), 2);
    for request in source.requests() {
        if request.path == lookup_path(FLEET) {
            assert_eq!(
                header(&request, "accept"),
                Some("application/vnd.github+json")
            );
        }
    }
}

#[test]
fn a_rate_limited_lookup_names_the_limit_and_the_token_variable() {
    let source = FixtureReleaseSource::new().unwrap();
    source.set_responses(&lookup_path(FLEET), vec![SourceResponse::RateLimit]);
    let (url, detail, bound) = network(client(&source).checksum(&release(Role::Hub)).unwrap_err());
    assert!(url.ends_with(&lookup_path(FLEET)));
    assert!(
        detail.contains("rate limit") && detail.contains("GITHUB_TOKEN"),
        "{detail}"
    );
    assert_eq!(bound, None);

    source.set_responses(
        &archive_path(FLEET, "winter-hub"),
        vec![SourceResponse::Status(500)],
    );
    let (_, detail, _) = network(
        client(&source)
            .download(&release(Role::Hub), &mut Vec::new())
            .unwrap_err(),
    );
    assert!(detail.contains("500"), "{detail}");
}

#[test]
fn no_request_carries_authorization_and_no_error_text_holds_the_token() {
    let source = FixtureReleaseSource::new().unwrap();
    let other = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, "winter-hub");
    publish(&other, FLEET, "winter-hub");
    source.set_responses(
        &archive_path(FLEET, "winter-hub"),
        vec![SourceResponse::Redirect(format!(
            "{}{}",
            other.http_base,
            archive_path(FLEET, "winter-hub")
        ))],
    );
    let client = client(&source);
    client
        .download(&release(Role::Hub), &mut Vec::new())
        .unwrap();
    client.checksum(&release(Role::Hub)).unwrap();
    let mut errors = Vec::new();
    errors.push(client.checksum(&release(Role::Runner)).unwrap_err());
    source.set_responses(&lookup_path(FLEET), vec![SourceResponse::RateLimit]);
    source.set_responses(&archive_path(FLEET, "winter-runner"), vec![]);
    errors.push(
        client
            .download(&release(Role::Runner), &mut Vec::new())
            .unwrap_err(),
    );
    errors.push(client.checksum(&release(Role::Runner)).unwrap_err());
    let bad = GitHubReleases::from_environment(
        &refused(
            &source,
            &[
                ("HTTPS_PROXY", "socks5://nope"),
                ("WINTER_RELEASE_DOWNLOAD_URL", "ftp://x"),
            ],
        ),
        "7.6.5-component",
        limits(),
    );
    errors.push(bad.checksum(&release(Role::Hub)).unwrap_err());
    for error in errors {
        assert!(!format!("{error} {error:?}").contains(TOKEN));
    }
    let requests: Vec<_> = source
        .requests()
        .into_iter()
        .chain(other.requests())
        .collect();
    assert!(requests.len() >= 6);
    for request in requests {
        assert_eq!(header(&request, "authorization"), None, "{}", request.path);
    }
}

#[test]
fn a_bound_fork_changes_only_its_role_and_never_falls_back() {
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, "winter-hub");
    publish(&source, FLEET, "winter-runner");
    publish(&source, "example/fork", "winter-hub");
    let hub_fork = fork(Role::Hub, "Example/Fork");
    let snapshot = snapshot(
        &source,
        &[
            OnlineInput::ReleaseRepo(Role::Hub, "Example/Fork"),
            OnlineInput::ReleaseRepo(Role::Runner, "Example/Fork"),
        ],
    );
    let forked = GitHubReleases::from_environment(&snapshot, "7.6.5-component", limits())
        .with_release_fork(&hub_fork);
    forked.checksum(&release(Role::Hub)).unwrap();
    forked
        .download(&release(Role::Hub), &mut Vec::new())
        .unwrap();
    assert_eq!(source.count(&archive_path("example/fork", "winter-hub")), 1);
    assert_eq!(
        source.count(&format!(
            "{}.sha256",
            archive_path("example/fork", "winter-hub")
        )),
        1
    );
    assert_eq!(source.count(&archive_path(FLEET, "winter-hub")), 0);
    // The runner shares the official repository and is not the fork's role.
    forked
        .download(&release(Role::Runner), &mut Vec::new())
        .unwrap();
    assert_eq!(source.count(&archive_path(FLEET, "winter-runner")), 1);
    assert_eq!(
        source.count(&archive_path("example/fork", "winter-runner")),
        0
    );

    // A fork without the release is an unknown version even though the official one has it.
    let missing = FixtureReleaseSource::new().unwrap();
    publish(&missing, FLEET, "winter-hub");
    publish(&missing, FLEET, "winter-runner");
    let snapshot = self::snapshot(&missing, &[]);
    for role in [Role::Hub, Role::Runner] {
        let forked = GitHubReleases::from_environment(&snapshot, "7.6.5-component", limits())
            .with_release_fork(&fork(role, "Example/Fork"));
        for error in [
            forked.checksum(&release(role)).unwrap_err(),
            forked
                .download(&release(role), &mut Vec::new())
                .unwrap_err(),
        ] {
            assert!(
                matches!(&error, SourceError::UnknownVersion { repository } if repository == "example/fork"),
                "{error:?}"
            );
        }
    }
    assert_eq!(missing.count(&lookup_path("example/fork")), 4);
    assert_eq!(missing.count(&lookup_path(FLEET)), 0);
    assert_eq!(missing.count(&archive_path(FLEET, "winter-hub")), 0);

    // A plain client from the same snapshot still asks for the official repository.
    let plain = GitHubReleases::from_environment(&snapshot, "7.6.5-component", limits());
    plain.checksum(&release(Role::Hub)).unwrap();
    assert_eq!(
        missing.count(&format!("{}.sha256", archive_path(FLEET, "winter-hub"))),
        1
    );
}

#[test]
fn up_to_five_loopback_redirects_are_followed_and_the_original_url_is_returned() {
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, "winter-hub");
    let path = archive_path(FLEET, "winter-hub");
    let hop = || SourceResponse::Redirect(format!("{}{path}", source.http_base));
    source.set_responses(&path, (0..5).map(|_| hop()).collect());
    let mut bytes = Vec::new();
    let url = client(&source)
        .download(&release(Role::Hub), &mut bytes)
        .unwrap();
    assert_eq!(url, format!("{}{path}", source.http_base));
    assert_eq!(bytes, ARCHIVE);
    assert_eq!(source.count(&path), 6);

    source.set_responses(&path, (0..6).map(|_| hop()).collect());
    let mut bytes = Vec::new();
    let (_, detail, _) = network(
        client(&source)
            .download(&release(Role::Hub), &mut bytes)
            .unwrap_err(),
    );
    assert!(detail.contains("more than 5 redirects"), "{detail}");
    assert!(bytes.is_empty());
    assert_eq!(source.count(&path), 6 + 6);
}

#[test]
fn a_redirect_to_non_loopback_http_is_refused_before_connecting_or_writing() {
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, "winter-hub");
    let path = archive_path(FLEET, "winter-hub");
    source.set_responses(
        &path,
        vec![SourceResponse::Redirect(
            "http://release-cdn.invalid/blob?sig=secret".into(),
        )],
    );
    let mut bytes = Vec::new();
    let (_, detail, _) = network(
        client(&source)
            .download(&release(Role::Hub), &mut bytes)
            .unwrap_err(),
    );
    assert!(
        detail.contains("http://release-cdn.invalid/blob"),
        "{detail}"
    );
    assert!(!detail.contains("secret"));
    assert!(bytes.is_empty());
    assert_eq!(source.count(&path), 1);
}

#[test]
fn requests_are_tunnelled_through_the_proxy_unless_no_proxy_matches_their_host() {
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, "winter-hub");
    let address = source
        .http_base
        .strip_prefix("http://")
        .unwrap()
        .parse()
        .unwrap();
    let proxy = FixtureConnectProxy::new(vec![address]).unwrap();
    let proxy_url = format!("http://{}", proxy.address);
    let through = |extra: &[OnlineInput]| {
        let mut entries = vec![OnlineInput::Proxy(ProxyVariable::Https, &proxy_url)];
        entries.extend_from_slice(extra);
        GitHubReleases::from_environment(&snapshot(&source, &entries), "7.6.5-component", limits())
    };
    let client = through(&[]);
    client.checksum(&release(Role::Hub)).unwrap();
    assert_eq!(proxy.authorities(), [address.to_string()]);

    let direct = through(&[OnlineInput::NoProxy(" example.com , 127.0.0.1 ,")]);
    direct.checksum(&release(Role::Hub)).unwrap();
    assert_eq!(
        proxy.authorities().len(),
        1,
        "the bypassed request skipped the proxy"
    );
    let lowercase = through(&[OnlineInput::NoProxyLowercase("127.0.0.1")]);
    lowercase.checksum(&release(Role::Hub)).unwrap();
    assert_eq!(proxy.authorities().len(), 1);
}

#[test]
fn an_unusable_base_or_proxy_names_its_variable_and_never_connects() {
    let source = FixtureReleaseSource::new().unwrap();
    publish(&source, FLEET, "winter-hub");
    for (variable, value) in [
        ("WINTER_RELEASE_DOWNLOAD_URL", "http://example.com"),
        ("WINTER_RELEASE_API_URL", "ftp://example.com"),
        ("HTTPS_PROXY", "not a url"),
    ] {
        let client = GitHubReleases::from_environment(
            &refused(&source, &[(variable, value)]),
            "7.6.5-component",
            limits(),
        );
        for error in [
            client.checksum(&release(Role::Hub)).unwrap_err(),
            client
                .download(&release(Role::Hub), &mut Vec::new())
                .unwrap_err(),
        ] {
            let (url, detail, _) = network(error);
            assert_eq!(url, variable);
            assert!(!detail.contains(value));
        }
    }
    assert!(source.requests().is_empty());
}
