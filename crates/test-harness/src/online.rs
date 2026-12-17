//! The environment of an online launch: both release endpoints at loopback fixtures, and nothing
//! about the network but what a test names.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};

use winter_platform::Role;

use crate::{FixtureReleaseSource, Invocation, RuntimeFixture, assert_no_ancestor_selection};

const DOWNLOAD_URL: &str = "WINTER_RELEASE_DOWNLOAD_URL";
const API_URL: &str = "WINTER_RELEASE_API_URL";

/// A proxy variable, by the case of its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProxyVariable {
    Https,
    HttpsLowercase,
    Http,
    HttpLowercase,
    All,
    AllLowercase,
}

impl ProxyVariable {
    const fn name(self) -> &'static str {
        match self {
            Self::Https => "HTTPS_PROXY",
            Self::HttpsLowercase => "https_proxy",
            Self::Http => "HTTP_PROXY",
            Self::HttpLowercase => "http_proxy",
            Self::All => "ALL_PROXY",
            Self::AllLowercase => "all_proxy",
        }
    }
}

/// An input a test opts into, beyond the two release endpoints.
#[derive(Clone, Copy, Debug)]
pub enum OnlineInput<'a> {
    /// Both release endpoints at this loopback base, in place of the source's HTTP one.
    Base(&'a str),
    /// `GITHUB_TOKEN`.
    Token(&'a str),
    /// A proxy, which must be on loopback.
    Proxy(ProxyVariable, &'a str),
    /// `NO_PROXY`.
    NoProxy(&'a str),
    /// `no_proxy`.
    NoProxyLowercase(&'a str),
    /// `SSL_CERT_FILE`.
    SslCertFile(&'a Path),
    /// The role's `WINTER_<ROLE>_RELEASE_REPO`.
    ReleaseRepo(Role, &'a str),
    /// `WINTER_OFFLINE`, whatever its value.
    Offline(&'a str),
}

/// The network variables of a launch against `source`: both release endpoints and `inputs`.
///
/// # Panics
///
/// When an endpoint or a proxy is not on loopback. A case that refuses such a value replaces it
/// in the returned pairs.
pub fn online_environment(
    source: &FixtureReleaseSource,
    inputs: &[OnlineInput],
) -> Vec<(OsString, OsString)> {
    let mut base = source.http_base.as_str();
    let mut environment = BTreeMap::<&str, OsString>::new();
    let mut proxies = Vec::new();
    for input in inputs {
        let (name, value): (&str, OsString) = match *input {
            OnlineInput::Base(value) => {
                base = value;
                continue;
            }
            OnlineInput::Token(value) => ("GITHUB_TOKEN", value.into()),
            OnlineInput::Proxy(variable, value) => {
                proxies.push((variable.name(), value));
                (variable.name(), value.into())
            }
            OnlineInput::NoProxy(value) => ("NO_PROXY", value.into()),
            OnlineInput::NoProxyLowercase(value) => ("no_proxy", value.into()),
            OnlineInput::SslCertFile(path) => ("SSL_CERT_FILE", path.into()),
            OnlineInput::ReleaseRepo(role, value) => (release_repo(role), value.into()),
            OnlineInput::Offline(value) => ("WINTER_OFFLINE", value.into()),
        };
        environment.insert(name, value);
    }
    for (name, value) in proxies.into_iter().chain([(DOWNLOAD_URL, base)]) {
        assert!(
            is_loopback(value),
            "{name}={value} is not a loopback fixture"
        );
    }
    environment.insert(DOWNLOAD_URL, base.into());
    environment.insert(API_URL, base.into());
    environment
        .into_iter()
        .map(|(name, value)| (name.into(), value))
        .collect()
}

/// [`RuntimeFixture::invocation`] of `executable` with [`online_environment`] added.
///
/// # Panics
///
/// As [`online_environment`], and as [`assert_no_ancestor_selection`] on the fixture tree.
pub fn online_invocation(
    fixture: &RuntimeFixture,
    executable: impl Into<PathBuf>,
    source: &FixtureReleaseSource,
    inputs: &[OnlineInput],
) -> Invocation {
    assert_no_ancestor_selection(fixture.path());
    let mut call = fixture.invocation(executable);
    call.env.extend(online_environment(source, inputs));
    call
}

fn release_repo(role: Role) -> &'static str {
    match role {
        Role::Workspace => "WINTER_WORKSPACE_RELEASE_REPO",
        Role::Hub => "WINTER_HUB_RELEASE_REPO",
        Role::Runner => "WINTER_RUNNER_RELEASE_REPO",
    }
}

/// Whether `url` is exactly a `127.0.0.1` origin with a port: no user information, no other host.
fn is_loopback(url: &str) -> bool {
    ["http://127.0.0.1:", "https://127.0.0.1:"]
        .iter()
        .filter_map(|prefix| url.strip_prefix(prefix))
        .any(|rest| {
            rest.strip_suffix('/')
                .unwrap_or(rest)
                .parse::<u16>()
                .is_ok()
        })
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    fn pairs(entries: &[(&str, &str)]) -> BTreeMap<OsString, OsString> {
        entries
            .iter()
            .map(|&(name, value)| (name.into(), value.into()))
            .collect()
    }

    #[test]
    fn an_invocation_holds_the_fixture_tree_the_endpoints_and_the_named_inputs_only() {
        let fixture = RuntimeFixture::new().unwrap();
        let source = FixtureReleaseSource::new().unwrap();
        let base = source.http_base.as_str();
        let mut expected = fixture.invocation("/bin/true").env;
        expected.extend(pairs(&[(DOWNLOAD_URL, base), (API_URL, base)]));
        // Exact equality: nothing of the test process's environment is in it.
        let plain = online_invocation(&fixture, "/bin/true", &source, &[]);
        assert_eq!(plain.env, expected);

        let inputs = [
            OnlineInput::Base("https://127.0.0.1:1"),
            OnlineInput::Token("t"),
            OnlineInput::Proxy(ProxyVariable::Https, "http://127.0.0.1:2"),
            OnlineInput::Proxy(ProxyVariable::HttpsLowercase, "http://127.0.0.1:3"),
            OnlineInput::Proxy(ProxyVariable::Http, "http://127.0.0.1:4"),
            OnlineInput::Proxy(ProxyVariable::HttpLowercase, "http://127.0.0.1:5"),
            OnlineInput::Proxy(ProxyVariable::All, "http://127.0.0.1:6/"),
            OnlineInput::Proxy(ProxyVariable::AllLowercase, "http://127.0.0.1:7"),
            OnlineInput::NoProxy("a"),
            OnlineInput::NoProxyLowercase("b"),
            OnlineInput::SslCertFile(Path::new("/ca.pem")),
            OnlineInput::ReleaseRepo(Role::Workspace, "a/w"),
            OnlineInput::ReleaseRepo(Role::Hub, "a/h"),
            OnlineInput::ReleaseRepo(Role::Runner, "a/r"),
            OnlineInput::Offline("1"),
        ];
        expected.extend(pairs(&[
            (DOWNLOAD_URL, "https://127.0.0.1:1"),
            (API_URL, "https://127.0.0.1:1"),
            ("GITHUB_TOKEN", "t"),
            ("HTTPS_PROXY", "http://127.0.0.1:2"),
            ("https_proxy", "http://127.0.0.1:3"),
            ("HTTP_PROXY", "http://127.0.0.1:4"),
            ("http_proxy", "http://127.0.0.1:5"),
            ("ALL_PROXY", "http://127.0.0.1:6/"),
            ("all_proxy", "http://127.0.0.1:7"),
            ("NO_PROXY", "a"),
            ("no_proxy", "b"),
            ("SSL_CERT_FILE", "/ca.pem"),
            ("WINTER_WORKSPACE_RELEASE_REPO", "a/w"),
            ("WINTER_HUB_RELEASE_REPO", "a/h"),
            ("WINTER_RUNNER_RELEASE_REPO", "a/r"),
            ("WINTER_OFFLINE", "1"),
        ]));
        let chosen = online_invocation(&fixture, "/bin/true", &source, &inputs);
        assert_eq!(chosen.env, expected);
    }

    #[test]
    fn an_endpoint_or_proxy_off_loopback_is_rejected() {
        let source = FixtureReleaseSource::new().unwrap();
        for value in [
            "",
            "http://example.com",
            "ftp://127.0.0.1:1",
            "http://127.0.0.1",
            "http://127.0.0.1:1@example.com",
            "http://127.0.0.1.example.com:1",
        ] {
            for input in [
                OnlineInput::Base(value),
                OnlineInput::Proxy(ProxyVariable::All, value),
            ] {
                let rejected = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    online_environment(&source, &[input])
                }))
                .is_err();
                assert!(rejected, "{input:?}");
            }
        }
    }

    #[test]
    fn a_fixture_tree_under_a_selection_is_refused() {
        let tree = tempfile::tempdir().unwrap();
        fs::write(tree.path().join(".winterrc"), "").unwrap();
        let fixture = RuntimeFixture::new_in(tree.path()).unwrap();
        let source = FixtureReleaseSource::new().unwrap();
        let refused = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            online_invocation(&fixture, "/bin/true", &source, &[])
        }));
        assert!(refused.is_err());
    }
}
