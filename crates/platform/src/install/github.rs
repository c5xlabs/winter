//! The host adapter for [`ReleaseSource`] and [`crate::ReleaseCatalog`]: GitHub releases over
//! HTTP(S), through an optional `CONNECT` proxy.
//!
//! This is the only code that names `ureq`, `rustls` or `rustls-native-certs`; every `ureq`
//! error and status is translated into a [`SourceError`] here. Requests run over a private
//! one-request [`Transport`], so the request sequence and the redirect rules are testable
//! without a network.

use std::ffi::OsString;
use std::io::{self, Read, Write};
use std::sync::{Arc, OnceLock};

use ureq::http::Uri;

use super::{Bound, Limits, Release, ReleaseFork, ReleaseSource, SourceError};
use crate::dispatch::Role;

mod catalog;

const DEFAULT_DOWNLOAD: &str = "https://github.com";
const DEFAULT_API: &str = "https://api.github.com";
const DOWNLOAD_VARIABLE: &str = "WINTER_RELEASE_DOWNLOAD_URL";
const API_VARIABLE: &str = "WINTER_RELEASE_API_URL";
const RATE_LIMIT: &str = "GitHub API rate limit reached; set GITHUB_TOKEN to raise it";
/// The most a checksum body may hold.
const CHECKSUM_CAP: usize = 4096;
const MAX_REDIRECTS: usize = 5;

/// What the role table says about one role: its executable and its official repository.
struct RoleEntry {
    executable: &'static str,
    repository: &'static str,
}

/// The role table, compiled in; only a rehearsal fork substitutes a repository.
fn role_entry(role: Role) -> RoleEntry {
    match role {
        Role::Workspace => RoleEntry {
            executable: "winter-workspace",
            repository: "c5xlabs/winter-workspace",
        },
        Role::Hub => RoleEntry {
            executable: "winter-hub",
            repository: "c5xlabs/winter-fleet",
        },
        Role::Runner => RoleEntry {
            executable: "winter-runner",
            repository: "c5xlabs/winter-fleet",
        },
    }
}

/// A value of the snapshot that cannot be used, reported by the variable's name.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Unusable {
    variable: &'static str,
    detail: &'static str,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Base {
    /// Without a trailing `/`.
    url: String,
    is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ProxySetting {
    variable: &'static str,
    url: String,
}

/// What the snapshot gave.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Inputs {
    download: Result<Base, Unusable>,
    api: Result<Base, Unusable>,
    token: Option<String>,
    proxy: Result<Option<ProxySetting>, Unusable>,
    /// Trimmed and non-empty.
    no_proxy: Vec<String>,
}

fn lookup<'a>(
    snapshot: &'a [(OsString, OsString)],
    names: &[&'static str],
) -> Option<(&'static str, &'a OsString)> {
    names.iter().find_map(|&name| {
        snapshot
            .iter()
            .find(|(key, _)| key.as_os_str() == name)
            .map(|(_, value)| (name, value))
    })
}

fn base_from(
    snapshot: &[(OsString, OsString)],
    variable: &'static str,
    default: &str,
) -> Result<Base, Unusable> {
    let Some((_, value)) = lookup(snapshot, &[variable]) else {
        return Ok(Base {
            url: default.to_owned(),
            is_default: true,
        });
    };
    let unusable = Unusable {
        variable,
        detail: "must be an absolute https:// URL, or an http:// URL on a loopback host",
    };
    let text = value.to_str().ok_or_else(|| unusable.clone())?;
    let url = text.trim_end_matches('/');
    let uri = url.parse::<Uri>().map_err(|_| unusable.clone())?;
    let allowed = has_plain_authority(&uri)
        && match uri.scheme_str() {
            Some("https") => true,
            Some("http") => is_loopback(&uri),
            _ => false,
        }
        && uri.query().is_none();
    if !allowed {
        return Err(unusable);
    }
    Ok(Base {
        url: url.to_owned(),
        is_default: url == default,
    })
}

/// An authority with a host and no credentials, which an error would otherwise echo.
fn has_plain_authority(uri: &Uri) -> bool {
    uri.authority()
        .is_some_and(|authority| !authority.as_str().contains('@') && !authority.host().is_empty())
}

fn is_loopback(uri: &Uri) -> bool {
    uri.scheme_str() == Some("http")
        && matches!(uri.host(), Some("127.0.0.1" | "[::1]" | "localhost"))
}

impl Inputs {
    fn from_snapshot(snapshot: &[(OsString, OsString)]) -> Self {
        let token = lookup(snapshot, &["GITHUB_TOKEN"])
            .and_then(|(_, value)| value.to_str())
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let proxy = match snapshot_proxy(snapshot) {
            Some((variable, value)) => match value.to_str() {
                Some(url) => Ok(Some(ProxySetting {
                    variable,
                    url: url.to_owned(),
                })),
                None => Err(Unusable {
                    variable,
                    detail: "must be an absolute http:// or https:// URL",
                }),
            },
            None => Ok(None),
        };
        let proxy = proxy.and_then(|setting| match setting {
            Some(setting) if parse_proxy(&setting.url).is_none() => Err(Unusable {
                variable: setting.variable,
                detail: "must be an absolute http:// or https:// URL",
            }),
            other => Ok(other),
        });
        let no_proxy = lookup(snapshot, &["NO_PROXY", "no_proxy"])
            .and_then(|(_, value)| value.to_str())
            .map(|list| {
                list.split(',')
                    .map(str::trim)
                    .filter(|entry| !entry.is_empty())
                    .map(str::to_owned)
                    .collect()
            })
            .unwrap_or_default();
        Self {
            download: base_from(snapshot, DOWNLOAD_VARIABLE, DEFAULT_DOWNLOAD),
            api: base_from(snapshot, API_VARIABLE, DEFAULT_API),
            token,
            proxy,
            no_proxy,
        }
    }
}

/// The first of `HTTPS_PROXY`, `https_proxy` that is set and not empty.
fn snapshot_proxy(snapshot: &[(OsString, OsString)]) -> Option<(&'static str, &OsString)> {
    ["HTTPS_PROXY", "https_proxy"]
        .into_iter()
        .find_map(|name| lookup(snapshot, &[name]).filter(|(_, value)| !value.is_empty()))
}

/// The protocol and the pieces of an absolute `http://` or `https://` proxy URL.
struct ProxyParts {
    https: bool,
    host: String,
    port: Option<u16>,
    username: Option<String>,
    password: Option<String>,
}

fn parse_proxy(url: &str) -> Option<ProxyParts> {
    let uri = url.parse::<Uri>().ok()?;
    let https = match uri.scheme_str()? {
        "http" => false,
        "https" => true,
        _ => return None,
    };
    let authority = uri.authority()?;
    if authority.host().is_empty() {
        return None;
    }
    let (username, password) = match authority.as_str().rsplit_once('@') {
        Some((userinfo, _)) => match userinfo.split_once(':') {
            Some((user, password)) => (Some(decode(user)?), Some(decode(password)?)),
            None => (Some(decode(userinfo)?), None),
        },
        None => (None, None),
    };
    Some(ProxyParts {
        https,
        host: authority.host().to_owned(),
        port: authority.port_u16(),
        username,
        password,
    })
}

fn decode(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let digits = text.get(index + 1..index + 3)?;
            out.push(u8::from_str_radix(digits, 16).ok()?);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// The agent's proxy, always explicit: the snapshot's, or none. Never read from the process.
fn build_proxy(setting: Option<&ProxySetting>, no_proxy: &[String]) -> Option<ureq::Proxy> {
    let parts = parse_proxy(&setting?.url)?;
    let protocol = if parts.https {
        ureq::ProxyProtocol::Https
    } else {
        ureq::ProxyProtocol::Http
    };
    let mut builder = ureq::Proxy::builder(protocol).host(&parts.host);
    if let Some(port) = parts.port {
        builder = builder.port(port);
    }
    if let Some(username) = &parts.username {
        builder = builder.username(username);
    }
    if let Some(password) = &parts.password {
        builder = builder.password(password);
    }
    for entry in no_proxy {
        builder = builder.no_proxy(entry);
    }
    builder.build().ok()
}

/// One `GET`'s outcome from the transport.
struct Response {
    links: Vec<ureq::http::HeaderValue>,
    status: u16,
    location: Option<String>,
    rate_limit_remaining: Option<String>,
    body: Box<dyn Read>,
}

/// Why the transport could not complete a `GET`.
#[derive(Debug, PartialEq, Eq)]
struct TransportError {
    bound: Option<Bound>,
    detail: String,
}

/// The headers of one request, apart from `User-Agent`.
#[derive(Clone, Copy, Default)]
struct Headers<'a> {
    accept: Option<&'a str>,
    bearer: Option<&'a str>,
}

/// One `GET`, with no redirect followed and no status turned into an error.
trait Transport {
    fn get(&self, url: &str, headers: Headers<'_>) -> Result<Response, TransportError>;
}

/// The release source for GitHub, or a server that stands in for it.
pub struct GitHubReleases {
    inputs: Inputs,
    fork: Option<ReleaseFork>,
    limits: Limits,
    transport: Box<dyn Transport>,
}

impl GitHubReleases {
    /// Derives the bases, token and proxy from `inherited`; reads no process environment and
    /// makes no request. Every `WINTER_<ROLE>_RELEASE_REPO` is ignored: only
    /// [`with_release_fork`](Self::with_release_fork) rehearses a repository.
    pub fn from_environment(
        inherited: &[(OsString, OsString)],
        winter_version: &'static str,
        limits: Limits,
    ) -> Self {
        let inputs = Inputs::from_snapshot(inherited);
        let transport = UreqTransport::new(&inputs, limits, winter_version);
        Self::with_transport(inputs, limits, Box::new(transport))
    }

    /// Binds `fork` to its role: that role's checksum, archive, lookup and diagnostics use the
    /// fork's repository, with no fallback to the official one.
    pub fn with_release_fork(mut self, fork: &ReleaseFork) -> Self {
        self.fork = Some(fork.clone());
        self
    }

    fn with_transport(inputs: Inputs, limits: Limits, transport: Box<dyn Transport>) -> Self {
        Self {
            inputs,
            fork: None,
            limits,
            transport,
        }
    }

    fn repository(&self, role: Role) -> &str {
        match &self.fork {
            Some(fork) if fork.role() == role => fork.repository(),
            _ => role_entry(role).repository,
        }
    }

    /// Fails before any connection when the snapshot's bases or proxy are unusable.
    fn check_inputs(&self) -> Result<(&Base, &Base), SourceError> {
        let refuse = |unusable: &Unusable| SourceError::Network {
            url: unusable.variable.to_owned(),
            detail: unusable.detail.to_owned(),
            bound: None,
        };
        let download = self.inputs.download.as_ref().map_err(refuse)?;
        let api = self.inputs.api.as_ref().map_err(refuse)?;
        if let Err(unusable) = &self.inputs.proxy {
            return Err(refuse(unusable));
        }
        Ok((download, api))
    }

    /// The asset URL: `{download}/{repo}/releases/download/v{version}/{archive}{suffix}`.
    fn asset_url(download: &Base, release: &Release, repository: &str, suffix: &str) -> String {
        let entry = role_entry(release.role);
        format!(
            "{}/{repository}/releases/download/v{}/{}-{}.tar.xz{suffix}",
            download.url,
            release.version.as_str(),
            entry.executable,
            release.target,
        )
    }

    /// Gets `url`, following redirects itself; only the first request carries `headers`'
    /// credentials. `base` is the base the request began under.
    fn get(
        &self,
        base: &Base,
        url: &str,
        headers: Headers<'_>,
    ) -> Result<(Response, String), SourceError> {
        let mut current = url.to_owned();
        let mut followed = 0;
        let mut headers = headers;
        loop {
            let response =
                self.transport
                    .get(&current, headers)
                    .map_err(|error| SourceError::Network {
                        url: current.clone(),
                        detail: error.detail,
                        bound: error.bound,
                    })?;
            let (true, Some(location)) = (
                matches!(response.status, 301 | 302 | 303 | 307 | 308),
                response.location.as_deref(),
            ) else {
                return Ok((response, current));
            };
            if followed == MAX_REDIRECTS {
                return Err(network(&current, "more than 5 redirects"));
            }
            let target = resolve_location(&current, location)
                .ok_or_else(|| network(&current, "redirect to an unusable location refused"))?;
            check_redirect(base, &current, &target)?;
            followed += 1;
            current = target;
            headers.bearer = None;
        }
    }

    /// Tells an unknown version from a missing target, after a `404`.
    fn tell_missing(&self, api: &Base, release: &Release, repository: &str) -> SourceError {
        let url = format!(
            "{}/repos/{repository}/releases/tags/v{}",
            api.url,
            release.version.as_str()
        );
        match self.api_get(api, &url) {
            Ok(response) if response.status == 404 => SourceError::UnknownVersion {
                repository: repository.to_owned(),
            },
            Ok(_) => SourceError::NotPublishedForTarget {
                repository: repository.to_owned(),
            },
            Err(error) => error,
        }
    }

    /// Only 200 and 404 have endpoint-specific meanings.
    fn api_get(&self, api: &Base, url: &str) -> Result<Response, SourceError> {
        let token = self.inputs.token.as_deref().filter(|_| api.is_default);
        let accept = Some("application/vnd.github+json");
        let mut attempt = self.get(
            api,
            url,
            Headers {
                accept,
                bearer: token,
            },
        );
        if token.is_some() && matches!(&attempt, Ok((response, _)) if response.status == 401) {
            attempt = self.get(
                api,
                url,
                Headers {
                    accept,
                    bearer: None,
                },
            );
        }
        let (response, url) = attempt?;
        let limited = matches!(response.status, 403 | 429)
            && response.rate_limit_remaining.as_deref().map(str::trim) == Some("0");
        match response.status {
            200 | 404 => Ok(response),
            _ if limited => Err(network(&url, RATE_LIMIT)),
            status => Err(network(&url, &format!("HTTP status {status}"))),
        }
    }

    /// Opens the asset at `suffix`, or says why it is not there.
    fn open(&self, release: &Release, suffix: &str) -> Result<(Response, String), SourceError> {
        let (download, api) = self.check_inputs()?;
        let repository = self.repository(release.role);
        let url = Self::asset_url(download, release, repository, suffix);
        let (response, _) = self.get(download, &url, Headers::default())?;
        match response.status {
            200 => Ok((response, url)),
            404 => Err(self.tell_missing(api, release, repository)),
            status => Err(network(&url, &format!("HTTP status {status}"))),
        }
    }
}

impl ReleaseSource for GitHubReleases {
    fn checksum(&self, release: &Release) -> Result<[u8; 32], SourceError> {
        let (mut response, url) = self.open(release, ".sha256")?;
        let malformed = || SourceError::MalformedChecksum { url: url.clone() };
        let mut body = Vec::new();
        (&mut response.body)
            .take(CHECKSUM_CAP as u64 + 1)
            .read_to_end(&mut body)
            .map_err(|error| read_failure(&url, &error))?;
        if body.len() > CHECKSUM_CAP {
            return Err(malformed());
        }
        parse_checksum(&body).ok_or_else(malformed)
    }

    fn download(&self, release: &Release, into: &mut dyn Write) -> Result<String, SourceError> {
        let (mut response, url) = self.open(release, "")?;
        let mut total: u64 = 0;
        let mut buffer = [0u8; 16 * 1024];
        loop {
            let read = match response.body.read(&mut buffer) {
                Ok(0) => return Ok(url),
                Ok(read) => read,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(error) => return Err(read_failure(&url, &error)),
            };
            total += read as u64;
            if total > self.limits.archive {
                return Err(SourceError::Network {
                    url,
                    detail: format!("archive is larger than {} bytes", self.limits.archive),
                    bound: Some(Bound::Size),
                });
            }
            into.write_all(&buffer[..read])
                .map_err(|error| network(&url, &format!("cannot write the archive: {error}")))?;
        }
    }
}

fn network(url: &str, detail: &str) -> SourceError {
    SourceError::Network {
        url: url.to_owned(),
        detail: detail.to_owned(),
        bound: None,
    }
}

/// A failed read of a body that had begun.
fn read_failure(url: &str, error: &io::Error) -> SourceError {
    let (bound, detail) = classify_read(error);
    SourceError::Network {
        url: url.to_owned(),
        detail,
        bound,
    }
}

fn classify_read(error: &io::Error) -> (Option<Bound>, String) {
    match error
        .get_ref()
        .and_then(|inner| inner.downcast_ref::<ureq::Error>())
    {
        Some(inner) => classify(inner),
        None if matches!(
            error.kind(),
            io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
        ) =>
        {
            (
                Some(Bound::Stall),
                "no bytes within the stall limit".to_owned(),
            )
        }
        None => (None, error.to_string()),
    }
}

/// Maps a `ureq` failure to the bound it reached and a description naming it.
fn classify(error: &ureq::Error) -> (Option<Bound>, String) {
    match error {
        ureq::Error::Timeout(ureq::Timeout::Resolve | ureq::Timeout::Connect) => (
            Some(Bound::Connect),
            "could not resolve and connect within the connect limit".to_owned(),
        ),
        ureq::Error::Timeout(ureq::Timeout::PerRead) => (
            Some(Bound::Stall),
            "no bytes within the stall limit".to_owned(),
        ),
        other => (None, other.to_string()),
    }
}

/// The first 64 characters of `body`, as hex of either case.
fn parse_checksum(body: &[u8]) -> Option<[u8; 32]> {
    let digits = body.get(..64)?;
    let mut sum = [0u8; 32];
    for (byte, pair) in sum.iter_mut().zip(digits.chunks(2)) {
        let pair = std::str::from_utf8(pair).ok()?;
        if !pair.bytes().all(|digit| digit.is_ascii_hexdigit()) {
            return None;
        }
        *byte = u8::from_str_radix(pair, 16).ok()?;
    }
    Some(sum)
}

/// `location` resolved against the URL it was answered to.
fn resolve_location(current: &str, location: &str) -> Option<String> {
    let current_uri = current.parse::<Uri>().ok()?;
    let scheme = current_uri.scheme_str()?;
    let authority = current_uri.authority()?.as_str();
    let resolved = if location.contains("://") {
        location.to_owned()
    } else if let Some(rest) = location.strip_prefix("//") {
        format!("{scheme}://{rest}")
    } else if location.starts_with('/') {
        format!("{scheme}://{authority}{location}")
    } else {
        let path = current_uri.path();
        let directory = &path[..path.rfind('/').map_or(0, |at| at + 1)];
        format!("{scheme}://{authority}{directory}{location}")
    };
    let uri = resolved.parse::<Uri>().ok()?;
    (has_plain_authority(&uri) && matches!(uri.scheme_str(), Some("http" | "https")))
        .then_some(resolved)
}

/// Allows a redirect to `https`, or between loopback `http` hosts when the whole chain is
/// loopback `http`.
fn check_redirect(base: &Base, current: &str, target: &str) -> Result<(), SourceError> {
    let is_http_loopback = |url: &str| url.parse::<Uri>().is_ok_and(|uri| is_loopback(&uri));
    let to_https = target.starts_with("https://");
    let loopback_chain =
        is_http_loopback(&base.url) && is_http_loopback(current) && is_http_loopback(target);
    if to_https || loopback_chain {
        return Ok(());
    }
    let shown = target.split(['?', '#']).next().unwrap_or(target);
    Err(network(
        current,
        &format!("redirect to non-HTTPS {shown} refused"),
    ))
}

/// The transport over `ureq`, building its agent at the first request that needs it.
struct UreqTransport {
    proxy_uses_tls: bool,
    /// For requests that never touch TLS: no roots are loaded.
    plain: OnceLock<Result<ureq::Agent, String>>,
    /// For the first request that does: loads the host's roots then.
    secure: OnceLock<Result<ureq::Agent, String>>,
    proxy: Result<Option<ProxySetting>, Unusable>,
    no_proxy: Vec<String>,
    limits: Limits,
    user_agent: String,
}

impl UreqTransport {
    fn new(inputs: &Inputs, limits: Limits, winter_version: &str) -> Self {
        let proxy_uses_tls = matches!(&inputs.proxy, Ok(Some(setting))
            if parse_proxy(&setting.url).is_some_and(|parts| parts.https));
        Self {
            proxy_uses_tls,
            plain: OnceLock::new(),
            secure: OnceLock::new(),
            proxy: inputs.proxy.clone(),
            no_proxy: inputs.no_proxy.clone(),
            limits,
            user_agent: format!("winter/{winter_version}"),
        }
    }

    fn config(&self, roots: Option<Vec<ureq::tls::Certificate<'static>>>) -> ureq::config::Config {
        let setting = self.proxy.as_ref().ok().and_then(Option::as_ref);
        let mut tls = ureq::tls::TlsConfig::builder()
            .provider(ureq::tls::TlsProvider::Rustls)
            .unversioned_rustls_crypto_provider(ring_provider());
        if let Some(roots) = roots {
            tls = tls.root_certs(ureq::tls::RootCerts::Specific(Arc::new(roots)));
        }
        ureq::config::Config::builder()
            .http_status_as_error(false)
            .max_redirects(0)
            .max_redirects_will_error(false)
            .proxy(build_proxy(setting, &self.no_proxy))
            .user_agent(self.user_agent.as_str())
            .timeout_resolve(Some(self.limits.connect))
            .timeout_connect(Some(self.limits.connect))
            .timeout_per_read(Some(self.limits.stall))
            .tls_config(tls.build())
            .build()
    }

    fn agent(&self, secure: bool) -> Result<&ureq::Agent, TransportError> {
        let built = if secure {
            self.secure.get_or_init(|| {
                let roots = load_roots()?;
                Ok(self.config(Some(roots)).new_agent())
            })
        } else {
            self.plain.get_or_init(|| Ok(self.config(None).new_agent()))
        };
        built.as_ref().map_err(|detail| TransportError {
            bound: None,
            detail: detail.clone(),
        })
    }
}

/// The `ring` provider for `ureq`'s `rustls`.
fn ring_provider() -> Arc<rustls::crypto::CryptoProvider> {
    // `rustls` deprecated this constructor in 0.23.48; `ureq` still needs a provider handed to
    // it, and the choice is `decision:component-install/https-client`.
    #[allow(deprecated)]
    Arc::new(rustls::crypto::ring::default_provider())
}

/// The host's trusted roots; a store that yields none fails the request.
fn load_roots() -> Result<Vec<ureq::tls::Certificate<'static>>, String> {
    let loaded = rustls_native_certs::load_native_certs();
    if loaded.certs.is_empty() {
        return Err(
            "the host certificate store has no root certificates (see SSL_CERT_FILE and SSL_CERT_DIR)"
                .to_owned(),
        );
    }
    Ok(loaded
        .certs
        .iter()
        .map(|der| ureq::tls::Certificate::from_der(der.as_ref()).to_owned())
        .collect())
}

impl Transport for UreqTransport {
    fn get(&self, url: &str, headers: Headers<'_>) -> Result<Response, TransportError> {
        let secure = self.proxy_uses_tls || url.starts_with("https://");
        let agent = self.agent(secure)?;
        let mut request = agent.get(url);
        if let Some(accept) = headers.accept {
            request = request.header("Accept", accept);
        }
        if let Some(token) = headers.bearer {
            request = request.header("Authorization", format!("Bearer {token}"));
        }
        let response = request.call().map_err(|error| {
            let (bound, detail) = classify(&error);
            TransportError { bound, detail }
        })?;
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .and_then(|value| value.to_str().ok())
                .map(str::to_owned)
        };
        Ok(Response {
            links: response.headers().get_all("link").iter().cloned().collect(),
            status: response.status().as_u16(),
            location: header("location"),
            rate_limit_remaining: header("x-ratelimit-remaining"),
            body: Box::new(response.into_body().into_reader()),
        })
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::collections::VecDeque;
    use std::io::Cursor;
    use std::rc::Rc;
    use std::time::Duration;

    use super::*;
    use crate::selection::Version;
    use crate::{CatalogFault, ReleaseCatalog, latest_stable};

    type Seen = Rc<RefCell<Vec<(String, Option<String>, Option<String>)>>>;

    struct Scripted {
        answers: RefCell<VecDeque<Result<Response, TransportError>>>,
        seen: Seen,
    }

    impl Transport for Scripted {
        fn get(&self, url: &str, headers: Headers<'_>) -> Result<Response, TransportError> {
            self.seen.borrow_mut().push((
                url.to_owned(),
                headers.accept.map(str::to_owned),
                headers.bearer.map(str::to_owned),
            ));
            self.answers
                .borrow_mut()
                .pop_front()
                .expect("an unscripted request")
        }
    }

    fn answer(status: u16, body: &[u8]) -> Result<Response, TransportError> {
        Ok(Response {
            links: Vec::new(),
            status,
            location: None,
            rate_limit_remaining: None,
            body: Box::new(Cursor::new(body.to_vec())),
        })
    }

    fn redirect(to: &str) -> Result<Response, TransportError> {
        Ok(Response {
            location: Some(to.to_owned()),
            ..answer(302, b"").unwrap()
        })
    }

    fn env(entries: &[(&str, &str)]) -> Vec<(OsString, OsString)> {
        entries
            .iter()
            .map(|(key, value)| (key.into(), value.into()))
            .collect()
    }

    fn release() -> Release {
        Release {
            role: Role::Hub,
            version: Version::parse("1.9.2").unwrap(),
            target: "t-t",
        }
    }

    fn scripted(
        snapshot: &[(&str, &str)],
        answers: Vec<Result<Response, TransportError>>,
    ) -> (GitHubReleases, Seen) {
        let seen = Seen::default();
        let transport = Scripted {
            answers: RefCell::new(answers.into()),
            seen: seen.clone(),
        };
        let inputs = Inputs::from_snapshot(&env(snapshot));
        let source = GitHubReleases::with_transport(inputs, Limits::DEFAULT, Box::new(transport));
        (source, seen)
    }

    fn failure(error: SourceError) -> (String, String, Option<Bound>) {
        match error {
            SourceError::Network { url, detail, bound } => (url, detail, bound),
            other => panic!("expected Network, got {other:?}"),
        }
    }

    #[test]
    fn an_unusable_base_or_proxy_fails_every_call_naming_the_variable_before_connecting() {
        let secret = "s3cret-value";
        let cases = [
            (
                "WINTER_RELEASE_DOWNLOAD_URL",
                format!("ftp://{secret}.example"),
            ),
            (
                "WINTER_RELEASE_DOWNLOAD_URL",
                format!("http://{secret}.example"),
            ),
            (
                "WINTER_RELEASE_DOWNLOAD_URL",
                format!("https://u:{secret}@example.com"),
            ),
            ("WINTER_RELEASE_DOWNLOAD_URL", secret.to_string()),
            ("WINTER_RELEASE_DOWNLOAD_URL", String::new()),
            ("WINTER_RELEASE_API_URL", format!("http://{secret}.example")),
            ("HTTPS_PROXY", format!("socks5://{secret}:1080")),
            ("HTTPS_PROXY", secret.to_string()),
            ("https_proxy", format!("http://:{secret}@")),
        ];
        for (variable, value) in cases {
            let (source, seen) = scripted(&[(variable, &value)], vec![]);
            for call in 0..2 {
                let error = if call == 0 {
                    source.checksum(&release()).unwrap_err()
                } else {
                    source.download(&release(), &mut Vec::new()).unwrap_err()
                };
                let (url, detail, bound) = failure(error);
                assert_eq!((url.as_str(), bound), (variable, None), "{value}");
                assert!(!detail.contains(secret) && !url.contains(secret));
            }
            assert!(seen.borrow().is_empty(), "{variable}={value} connected");
        }
    }

    #[test]
    fn usable_bases_and_proxies_are_accepted() {
        for value in [
            "https://example.com",
            "https://example.com/",
            "http://127.0.0.1:8080",
            "http://localhost",
            "http://[::1]:9",
        ] {
            let inputs = Inputs::from_snapshot(&env(&[
                ("WINTER_RELEASE_DOWNLOAD_URL", value),
                ("WINTER_RELEASE_API_URL", value),
                ("HTTPS_PROXY", "http://proxy.example:3128"),
            ]));
            assert!(inputs.download.is_ok() && inputs.api.is_ok(), "{value}");
            assert!(matches!(inputs.proxy, Ok(Some(_))));
        }
        let inputs = Inputs::from_snapshot(&env(&[("HTTPS_PROXY", ""), ("https_proxy", "")]));
        assert_eq!(inputs.proxy, Ok(None));
        let inputs = Inputs::from_snapshot(&[]);
        assert_eq!(inputs.download.unwrap().url, "https://github.com");
        assert!(inputs.api.unwrap().is_default);
    }

    fn config_of(snapshot: &[(&str, &str)]) -> ureq::config::Config {
        let inputs = Inputs::from_snapshot(&env(snapshot));
        let limits = Limits {
            connect: Duration::from_millis(7),
            stall: Duration::from_millis(9),
            ..Limits::DEFAULT
        };
        UreqTransport::new(&inputs, limits, "9.9.9").config(None)
    }

    #[test]
    fn the_agents_proxy_is_always_explicit() {
        assert!(config_of(&[]).proxy().is_none());
        let config = config_of(&[
            ("HTTPS_PROXY", "http://user:p%40ss@proxy.example:3128"),
            ("NO_PROXY", " a.example , ,.b.example,,*"),
        ]);
        let proxy = config.proxy().unwrap();
        assert!(!proxy.is_from_env());
        assert_eq!((proxy.host(), proxy.port()), ("proxy.example", 3128));
        assert_eq!(
            (proxy.username(), proxy.password()),
            (Some("user"), Some("p@ss"))
        );
        let uri = |text: &str| text.parse::<Uri>().unwrap();
        assert!(proxy.is_no_proxy(&uri("http://a.example/")));
        assert!(proxy.is_no_proxy(&uri("http://x.b.example/")));
        let config = config_of(&[
            ("https_proxy", "https://proxy.example"),
            ("no_proxy", "a.example"),
        ]);
        let proxy = config.proxy().unwrap();
        assert_eq!(proxy.port(), 443);
        assert!(proxy.is_no_proxy(&uri("http://a.example/")));
        assert!(!proxy.is_no_proxy(&uri("http://z.example/")));
        let inputs = Inputs::from_snapshot(&env(&[("NO_PROXY", " a ,, b ,")]));
        assert_eq!(inputs.no_proxy, ["a", "b"]);
    }

    #[test]
    fn the_agent_follows_no_redirect_and_bounds_connecting_and_each_read() {
        let config = config_of(&[]);
        assert_eq!(config.max_redirects(), 0);
        assert!(!config.http_status_as_error());
        let timeouts = config.timeouts();
        assert_eq!(timeouts.resolve, Some(Duration::from_millis(7)));
        assert_eq!(timeouts.connect, Some(Duration::from_millis(7)));
        assert_eq!(config.timeout_per_read(), Some(Duration::from_millis(9)));
        assert_eq!(timeouts.global, None);
        assert_eq!(timeouts.per_call, None);
    }

    #[test]
    fn resolve_and_connect_timeouts_are_the_connect_bound_and_a_read_timeout_the_stall_bound() {
        for timeout in [ureq::Timeout::Resolve, ureq::Timeout::Connect] {
            assert_eq!(
                classify(&ureq::Error::Timeout(timeout)).0,
                Some(Bound::Connect)
            );
        }
        assert_eq!(
            classify(&ureq::Error::Timeout(ureq::Timeout::PerRead)).0,
            Some(Bound::Stall)
        );
        assert_eq!(classify(&ureq::Error::HostNotFound).0, None);
        let wrapped = ureq::Error::Timeout(ureq::Timeout::PerRead).into_io();
        assert_eq!(classify_read(&wrapped).0, Some(Bound::Stall));
    }

    fn lookup_script() -> Vec<Result<Response, TransportError>> {
        vec![answer(404, b""), answer(200, b"{}")]
    }

    fn row(tag: &str) -> serde_json::Value {
        serde_json::json!({
            "tag_name": tag, "draft": false, "prerelease": false, "ignored": 42,
            "assets": [{"name":"winter-hub-t-t.tar.xz","state":"uploaded"},
                       {"name":"winter-runner-t-t.tar.xz","state":"uploaded"}]
        })
    }

    fn page(rows: &[serde_json::Value], links: &[&str]) -> Result<Response, TransportError> {
        Ok(Response {
            links: links.iter().map(|s| s.parse().unwrap()).collect(),
            ..answer(200, &serde_json::to_vec(rows).unwrap())?
        })
    }

    const NEXT: &str = r#"<https://elsewhere.example/path?page=2>; rel="next""#;

    #[test]
    fn catalog_matches_only_uploaded_role_archives_and_classifies_before_deduplication() {
        let mut draft = row("v9.0.0");
        draft["draft"] = true.into();
        let mut other = row("v8.0.0");
        other["assets"][0]["name"] = "winter-hub-other.tar.xz".into();
        let mut pending = row("v7.0.0");
        pending["assets"][0]["state"] = "starter".into();
        let mut flagged = row("v6.0.0");
        flagged["prerelease"] = true.into();
        let suffix = row("v5.0.0-rc.1");
        let mut both = suffix.clone();
        both["prerelease"] = true.into();
        let rows = [
            draft,
            other,
            pending,
            flagged,
            suffix,
            row("v4"),
            row("3.0.0"),
            row("v2.0.0"),
            row("v1.0.0"),
        ];
        let (source, _) = scripted(
            &[],
            vec![
                page(&rows, &[NEXT]),
                page(&[both, row("v2.0.0")], &[]),
                page(&rows, &[]),
                page(&rows, &[]),
                page(&[], &[]),
            ],
        );
        let found = source.releases(Role::Hub, "t-t").unwrap();
        assert_eq!(
            found
                .iter()
                .map(|r| (r.version.as_str(), r.prerelease))
                .collect::<Vec<_>>(),
            [
                ("6.0.0", true),
                ("5.0.0-rc.1", true),
                ("2.0.0", false),
                ("1.0.0", false)
            ]
        );
        assert_eq!(
            latest_stable(Some(&source), Role::Hub, "t-t")
                .unwrap()
                .as_str(),
            "2.0.0"
        );
        assert_eq!(source.releases(Role::Runner, "t-t").unwrap(), found);
        assert!(source.releases(Role::Hub, "t-t").unwrap().is_empty());
    }

    #[test]
    fn catalog_requires_every_role_in_the_repository_on_the_same_tag_and_target() {
        let mut hub_only = row("v3.0.0");
        hub_only["assets"].as_array_mut().unwrap().remove(1);
        let mut runner_only = row("v2.0.0");
        runner_only["assets"].as_array_mut().unwrap().remove(0);
        let mut workspace = row("v1.0.0");
        workspace["assets"] =
            serde_json::json!([{"name":"winter-workspace-t-t.tar.xz","state":"uploaded"}]);
        for role in Role::ALL {
            let rows = [hub_only.clone(), runner_only.clone(), workspace.clone()];
            let (source, _) = scripted(&[], vec![page(&rows, &[])]);
            let releases = source.releases(role, "t-t").unwrap();
            if role == Role::Workspace {
                assert_eq!(releases.len(), 1);
                assert_eq!(releases[0].version.as_str(), "1.0.0");
            } else {
                assert!(releases.is_empty());
            }
        }
    }

    fn catalog_failure(answers: Vec<Result<Response, TransportError>>, page: u32) -> CatalogFault {
        let error = scripted(&[], answers)
            .0
            .releases(Role::Hub, "t-t")
            .unwrap_err();
        assert_eq!(
            (error.repository, error.page),
            ("c5xlabs/winter-fleet", page)
        );
        error.cause
    }

    #[test]
    fn catalog_accepts_uri_references_flags_and_extension_relations() {
        for link in [
            r#"<?page=2>; rel=next; x-flag"#,
            r#"</releases?page=2>; x-flag; rel="https://example.org/other next""#,
            r#"<../releases?%70age=%32>; rel="ne\xt urn:example:other""#,
        ] {
            let (source, seen) = scripted(
                &[],
                vec![page(&[row("v1.0.0")], &[link]), page(&[row("v2.0.0")], &[])],
            );
            let releases = source.releases(Role::Hub, "t-t").unwrap();
            assert_eq!(releases.len(), 2, "{link}");
            assert_eq!(seen.borrow().len(), 2);
        }
    }

    #[test]
    fn catalog_only_recognizes_relations_outside_quoted_values() {
        let link = r#"<https://x/?page=1>; rel=first; title="a, b; rel=\"next\"""#;
        let (source, _) = scripted(&[], vec![page(&[], &[link])]);
        assert!(source.releases(Role::Hub, "t-t").unwrap().is_empty());
    }

    #[test]
    fn catalog_rejects_incomplete_or_conflicting_pages() {
        let rows = [row("v1.0.0")];
        let mut conflict = rows.clone();
        conflict[0]["prerelease"] = true.into();
        assert!(
            matches!(catalog_failure(vec![page(&rows, &[NEXT]), page(&conflict, &[])], 2),
            CatalogFault::ConflictingTag(v) if v.as_str() == "1.0.0")
        );
        let mut missing = rows.clone();
        missing[0]["assets"][0]
            .as_object_mut()
            .unwrap()
            .remove("state");
        for bad in [
            answer(200, b"[{}]"),
            answer(200, br#"[["v1.0.0", false, false, []]]"#),
            answer(200, br#"[{"tag_name":"v1.0.0","draft":false,"prerelease":false,"assets":[["a","uploaded"]]}]"#),
            answer(200, b"["),
            page(&missing, &[]),
            page(&[], &[NEXT]),
            page(&rows, &["broken"]),
            page(&rows, &["<?page=2>; rel; x-flag"]),
            page(&rows, &["<?page=2>; rel=next; bad flag"]),
            page(&rows, &[r#"<?page=2>; rel="next /relative-relation""#]),
            page(&rows, &[r#"<?page=2>; rel="next https://x/%ZZ""#]),
            page(&rows, &["</bad%ZZ?page=2>; rel=next"]),
            page(&rows, &["<?page=2&%70age=3>; rel=next"]),
            page(&rows, &["<?page=2&page>; rel=next"]),
            page(&rows, &[r#"<https://x/?page=2>; rel=next; title="ok, here"junk"#]),
            page(&rows, &[r#"<https://x/?page=2>; rel=next; title="not; closed, yet"#]),
            page(&rows, &["<https://x/?page=2>; rel=next?"]),
            page(&rows, &[r#"<https://x/?page=2>; rel="next"; bad name=value"#]),
            page(&rows, &[r#"<https://x/?page=2>; bad/name=value; rel="next""#]),
            page(&rows, &[r#"<https://x/?page=2>; rel=next; title=a=b"#]),
            page(&rows, &[r#"<https://x/?page=2>; rel=next; title="unfinished\""#]),
            page(&rows, &[r#"<https://x/>; rel="next""#]),
            page(&rows, &[r#"<https://x/?page=3>; rel="next""#]),
            page(&rows, &[NEXT, r#"<https://y/?page=2>; rel="next""#]),
            page(&rows, &[r#"<https://x/?page=2&page=3>; rel="next""#]),
        ] {
            assert!(matches!(
                catalog_failure(vec![bad], 1),
                CatalogFault::InvalidPage
            ));
        }
    }

    #[test]
    fn catalog_bounds_pages_items_and_bytes_before_filtering() {
        let pages = (2..=101)
            .map(|n| {
                page(
                    &[row("ignored")],
                    &[&format!(r#"<https://x/?page={n}>; rel="next""#)],
                )
            })
            .collect();
        assert!(matches!(catalog_failure(pages, 100), CatalogFault::Limit));
        assert!(matches!(
            catalog_failure(vec![page(&vec![row("ignored"); 101], &[])], 1),
            CatalogFault::Limit
        ));
        let mut bytes = b"[]".to_vec();
        bytes.resize(8 * 1024 * 1024, b' ');
        let (source, _) = scripted(&[], vec![answer(200, &bytes)]);
        assert!(source.releases(Role::Hub, "t-t").unwrap().is_empty());
        bytes.push(b' ');
        assert!(matches!(
            catalog_failure(vec![answer(200, &bytes)], 1),
            CatalogFault::Limit
        ));
    }

    #[test]
    fn catalog_token_is_default_only_and_dropped_on_retry_and_redirect() {
        let token = ("GITHUB_TOKEN", "private");
        let (source, seen) = scripted(&[token], vec![answer(401, b""), answer(401, b"")]);
        let error = source.releases(Role::Hub, "t-t").unwrap_err();
        assert!(!error.to_string().contains("private"));
        assert_eq!(seen.borrow()[0].2.as_deref(), Some("private"));
        assert_eq!(seen.borrow()[1].2, None);
        let (source, seen) = scripted(
            &[token],
            vec![redirect("https://elsewhere.example/"), answer(200, b"[]")],
        );
        source.releases(Role::Hub, "t-t").unwrap();
        assert_eq!(seen.borrow()[1].2, None);
        let (source, seen) = scripted(
            &[token, (API_VARIABLE, "https://fixture.example")],
            vec![answer(401, b"")],
        );
        assert!(source.releases(Role::Hub, "t-t").is_err());
        assert_eq!(seen.borrow()[0].2, None);
    }

    #[test]
    fn catalog_preserves_transport_timeout_bounds() {
        for (timeout, expected) in [
            (ureq::Timeout::Resolve, Bound::Connect),
            (ureq::Timeout::Connect, Bound::Connect),
            (ureq::Timeout::PerRead, Bound::Stall),
        ] {
            let (bound, detail) = classify(&ureq::Error::Timeout(timeout));
            assert!(
                matches!(catalog_failure(vec![Err(TransportError { bound, detail })], 1),
                CatalogFault::Source(SourceError::Network { bound: Some(actual), .. }) if actual == expected)
            );
        }
    }

    #[test]
    fn the_token_goes_to_the_default_api_base_only() {
        let (source, seen) = scripted(&[("GITHUB_TOKEN", "tok")], lookup_script());
        assert!(matches!(
            source.checksum(&release()),
            Err(SourceError::NotPublishedForTarget { .. })
        ));
        let seen = seen.borrow();
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[0].2, None, "the asset request carries no token");
        assert_eq!(
            seen[1],
            (
                "https://api.github.com/repos/c5xlabs/winter-fleet/releases/tags/v1.9.2".into(),
                Some("application/vnd.github+json".into()),
                Some("tok".into())
            )
        );
        for api in ["https://api.example.com", "http://127.0.0.1:1"] {
            let (source, seen) = scripted(
                &[("GITHUB_TOKEN", "tok"), ("WINTER_RELEASE_API_URL", api)],
                lookup_script(),
            );
            let _ = source.checksum(&release());
            assert!(seen.borrow().iter().all(|(_, _, bearer)| bearer.is_none()));
        }
    }

    #[test]
    fn a_rejected_token_is_retried_once_without_it() {
        let (source, seen) = scripted(
            &[("GITHUB_TOKEN", "tok")],
            vec![answer(404, b""), answer(401, b""), answer(404, b"")],
        );
        assert!(matches!(
            source.checksum(&release()),
            Err(SourceError::UnknownVersion { repository }) if repository == "c5xlabs/winter-fleet"
        ));
        let bearers: Vec<_> = seen.borrow().iter().map(|seen| seen.2.clone()).collect();
        assert_eq!(bearers, [None, Some("tok".to_owned()), None]);

        let (source, seen) = scripted(
            &[("GITHUB_TOKEN", "tok")],
            vec![answer(404, b""), answer(401, b""), answer(401, b"")],
        );
        let (_, detail, _) = failure(source.checksum(&release()).unwrap_err());
        assert_eq!(detail, "HTTP status 401");
        assert_eq!(seen.borrow().len(), 3, "only one retry");

        let (source, seen) = scripted(&[], vec![answer(404, b""), answer(401, b"")]);
        assert!(source.checksum(&release()).is_err());
        assert_eq!(seen.borrow().len(), 2, "no retry without a token");
    }

    #[test]
    fn an_unusable_lookup_answer_names_the_status_or_the_rate_limit() {
        let limited = |status| {
            Ok(Response {
                rate_limit_remaining: Some("0".into()),
                ..answer(status, b"").unwrap()
            })
        };
        for status in [403, 429] {
            let (source, _) = scripted(&[], vec![answer(404, b""), limited(status)]);
            let (_, detail, _) = failure(source.checksum(&release()).unwrap_err());
            assert_eq!(detail, RATE_LIMIT);
        }
        let (source, _) = scripted(&[], vec![answer(404, b""), answer(403, b"")]);
        let (_, detail, _) = failure(source.checksum(&release()).unwrap_err());
        assert_eq!(detail, "HTTP status 403");
    }

    const SUM: &str = "00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ff00ffAbCdEf12";

    #[test]
    fn redirects_are_followed_without_credentials_and_the_requested_url_is_returned() {
        let (source, seen) = scripted(
            &[
                ("WINTER_RELEASE_DOWNLOAD_URL", "http://127.0.0.1:1"),
                ("GITHUB_TOKEN", "tok"),
            ],
            vec![
                redirect("/moved"),
                redirect("http://localhost:2/next/"),
                redirect("again"),
                answer(200, b"archive"),
            ],
        );
        let mut out = Vec::new();
        let url = source.download(&release(), &mut out).unwrap();
        assert_eq!(
            url,
            "http://127.0.0.1:1/c5xlabs/winter-fleet/releases/download/v1.9.2/winter-hub-t-t.tar.xz"
        );
        assert_eq!(out, b"archive");
        let urls: Vec<_> = seen.borrow().iter().map(|seen| seen.0.clone()).collect();
        assert_eq!(
            urls[1..],
            [
                "http://127.0.0.1:1/moved",
                "http://localhost:2/next/",
                "http://localhost:2/next/again"
            ]
        );
        assert!(seen.borrow().iter().all(|seen| seen.2.is_none()));
    }

    #[test]
    fn redirect_validation_refuses_https_to_http_even_between_loopback_hosts() {
        let loopback = Base {
            url: "http://127.0.0.1:1".into(),
            is_default: false,
        };
        let refusal = |current: &str, target: &str| {
            check_redirect(&loopback, current, target).map_err(failure)
        };
        let (url, detail, _) =
            refusal("https://127.0.0.1:2/a", "http://127.0.0.1:3/b").unwrap_err();
        assert_eq!(url, "https://127.0.0.1:2/a");
        assert!(detail.contains("http://127.0.0.1:3/b"));
        // The chain began on loopback http and then crossed to https: no way back.
        assert!(refusal("http://127.0.0.1:1/a", "https://127.0.0.1:2/b").is_ok());
        assert!(refusal("https://127.0.0.1:2/b", "http://localhost/c").is_err());
        assert!(refusal("http://127.0.0.1:1/a", "http://[::1]:3/b").is_ok());
        assert!(refusal("http://127.0.0.1:1/a", "http://example.com/b").is_err());
        let official = Base {
            url: "https://github.com".into(),
            is_default: true,
        };
        assert!(check_redirect(&official, "https://github.com/a", "https://cdn.example/b").is_ok());
        assert!(check_redirect(&official, "https://github.com/a", "http://127.0.0.1/b").is_err());
    }

    #[test]
    fn the_sixth_redirect_fails_and_a_refused_one_writes_nothing() {
        let hops = |count| (0..count).map(|_| redirect("/n")).collect::<Vec<_>>();
        let (source, seen) = scripted(&[("WINTER_RELEASE_DOWNLOAD_URL", "http://127.0.0.1:1")], {
            let mut answers = hops(5);
            answers.push(answer(200, b"ok"));
            answers
        });
        assert!(source.download(&release(), &mut Vec::new()).is_ok());
        assert_eq!(seen.borrow().len(), 6);
        let (source, _) = source_with_hops(6);
        let (_, detail, _) = failure(source.download(&release(), &mut Vec::new()).unwrap_err());
        assert_eq!(detail, "more than 5 redirects");

        let (source, seen) = scripted(
            &[("WINTER_RELEASE_DOWNLOAD_URL", "http://127.0.0.1:1")],
            vec![
                redirect("http://example.com/x?sig=secret"),
                answer(200, b"no"),
            ],
        );
        let mut out = Vec::new();
        let (_, detail, _) = failure(source.download(&release(), &mut out).unwrap_err());
        assert_eq!(detail, "redirect to non-HTTPS http://example.com/x refused");
        assert!(out.is_empty());
        assert_eq!(seen.borrow().len(), 1);
    }

    fn source_with_hops(count: usize) -> (GitHubReleases, Seen) {
        scripted(
            &[("WINTER_RELEASE_DOWNLOAD_URL", "http://127.0.0.1:1")],
            (0..count).map(|_| redirect("/n")).collect(),
        )
    }

    #[test]
    fn a_checksum_parses_in_either_case_and_malformed_ones_are_refused() {
        let (source, _) = scripted(&[], vec![answer(200, format!("{SUM}  file\n").as_bytes())]);
        let sum = source.checksum(&release()).unwrap();
        assert_eq!(sum[31], 0x12);
        assert_eq!(sum[30], 0xef);
        for body in [
            b"short".to_vec(),
            format!("{}g", &SUM[..63]).into_bytes(),
            vec![b'a'; 4097],
            Vec::new(),
        ] {
            let (source, _) = scripted(&[], vec![answer(200, &body)]);
            assert!(matches!(
                source.checksum(&release()),
                Err(SourceError::MalformedChecksum { .. })
            ));
        }
    }

    #[test]
    fn an_archive_over_the_limit_fails_with_the_size_bound_having_written_no_more() {
        let limits = Limits {
            archive: 20_000,
            ..Limits::DEFAULT
        };
        let build = |size: usize| {
            let transport = Scripted {
                answers: RefCell::new(vec![answer(200, &vec![7; size])].into()),
                seen: Seen::default(),
            };
            GitHubReleases::with_transport(Inputs::from_snapshot(&[]), limits, Box::new(transport))
        };
        let mut out = Vec::new();
        assert!(build(20_000).download(&release(), &mut out).is_ok());
        assert_eq!(out.len(), 20_000);
        let mut out = Vec::new();
        let (_, _, bound) = failure(build(20_001).download(&release(), &mut out).unwrap_err());
        assert_eq!(bound, Some(Bound::Size));
        assert!(out.len() as u64 <= limits.archive);
    }

    #[test]
    fn a_fork_changes_only_its_role_and_never_falls_back() {
        let fork = ReleaseFork::for_request(
            &super::super::InstallRequest {
                release: Some((Role::Hub, Version::parse("1.9.2").unwrap())),
            },
            &env(&[("WINTER_HUB_RELEASE_REPO", "Example/Fork")]),
        )
        .unwrap()
        .unwrap();
        let (source, seen) = scripted(&[], vec![answer(404, b""), answer(404, b"")]);
        let source = source.with_release_fork(&fork);
        assert!(matches!(
            source.checksum(&release()),
            Err(SourceError::UnknownVersion { repository }) if repository == "example/fork"
        ));
        let urls: Vec<_> = seen.borrow().iter().map(|seen| seen.0.clone()).collect();
        assert_eq!(urls.len(), 2);
        assert!(urls.iter().all(|url| url.contains("/example/fork/")));
        assert_eq!(source.repository(Role::Runner), "c5xlabs/winter-fleet");
        assert_eq!(
            source.repository(Role::Workspace),
            "c5xlabs/winter-workspace"
        );
    }
}
