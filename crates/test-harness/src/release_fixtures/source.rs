//! Loopback release server for installer tests. No request leaves the fixture.
use std::collections::{HashMap, VecDeque};
use std::io::{Read, Write};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};

/// PEM authority suitable for SSL_CERT_FILE.
pub const FIXTURE_CA: &[u8] = include_bytes!("certs/ca.pem");
const IO_BOUND: Duration = Duration::from_secs(2);
const REQUEST_BOUND: Duration = Duration::from_secs(10);

/// What a request asked for, by the shape of its path, whether or not anything is published there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RequestKind {
    /// A page of a repository's release collection.
    Collection,
    /// The release of one tag.
    Tag,
    Checksum,
    Archive,
    /// A path of no release route.
    Unmatched,
}

#[derive(Clone, Debug)]
pub struct RecordedRequest {
    /// The request target, query included.
    pub path: String,
    pub headers: Vec<(String, String)>,
    pub kind: RequestKind,
    /// The `owner/name` the path addresses; `None` when unmatched.
    pub repository: Option<String>,
    /// The page of a collection request.
    pub page: Option<u32>,
}

/// One release of a collection page, as the forge lists it.
#[derive(Clone, Debug)]
pub struct ReleaseRow {
    pub tag_name: String,
    pub draft: bool,
    pub prerelease: bool,
    /// Each asset's name and state.
    pub assets: Vec<(String, String)>,
}
impl ReleaseRow {
    /// A published, stable release with no assets.
    pub fn new(tag_name: &str) -> Self {
        Self {
            tag_name: tag_name.into(),
            draft: false,
            prerelease: false,
            assets: Vec::new(),
        }
    }
    pub fn asset(mut self, name: &str, state: &str) -> Self {
        self.assets.push((name.into(), state.into()));
        self
    }
    /// Lists the uploaded archive and checksum of `executable` for `target`.
    pub fn uploaded(self, executable: &str, target: &str) -> Self {
        let archive = format!("{executable}-{target}.tar.xz");
        self.asset(&archive, "uploaded")
            .asset(&format!("{archive}.sha256"), "uploaded")
    }
    fn json(&self) -> serde_json::Value {
        let assets: Vec<_> = self
            .assets
            .iter()
            .map(|(name, state)| serde_json::json!({"name": name, "state": state}))
            .collect();
        serde_json::json!({
            "tag_name": self.tag_name,
            "draft": self.draft,
            "prerelease": self.prerelease,
            "assets": assets,
        })
    }
}

/// One page of a release collection: its body, and its headers when they replace the default.
#[derive(Clone, Debug)]
pub struct CollectionPage {
    body: Vec<u8>,
    headers: Option<Vec<(String, String)>>,
}
impl CollectionPage {
    /// The page listing these releases.
    pub fn rows(rows: &[ReleaseRow]) -> Self {
        let rows: Vec<_> = rows.iter().map(ReleaseRow::json).collect();
        Self::raw(serde_json::Value::Array(rows).to_string())
    }
    /// A page with exactly these bytes, malformed ones included.
    pub fn raw(body: impl Into<Vec<u8>>) -> Self {
        Self {
            body: body.into(),
            headers: None,
        }
    }
    /// Sends these headers in place of the default `Link`, so none leaves the page without one.
    pub fn with_headers(mut self, headers: &[(&str, &str)]) -> Self {
        self.headers = Some(owned_headers(headers));
        self
    }
}

fn owned_headers(headers: &[(&str, &str)]) -> Vec<(String, String)> {
    headers
        .iter()
        .map(|&(name, value)| (name.into(), value.into()))
        .collect()
}

/// A response override, consumed once for its exact request path.
#[derive(Clone, Debug)]
pub enum SourceResponse {
    Status(u16),
    RateLimit,
    Corrupt,
    Truncate(usize),
    Stall(Duration),
    Hold(Hold, Box<SourceResponse>),
    Redirect(String),
    /// The inner response with these headers, each replacing a page header of the same name.
    Headers(Vec<(String, String)>, Box<SourceResponse>),
    Normal,
}

/// A causal rendezvous: wait for arrival before releasing a held response.
#[derive(Clone, Debug)]
pub struct Hold {
    state: Arc<(Mutex<(usize, bool)>, Condvar)>,
    lifetime: Duration,
}
impl Default for Hold {
    fn default() -> Self {
        Self::new(IO_BOUND)
    }
}
impl Hold {
    /// Bound each held response's lifetime, even when no release or teardown occurs.
    pub fn new(lifetime: Duration) -> Self {
        Self {
            state: Arc::new((Mutex::new((0, false)), Condvar::new())),
            lifetime,
        }
    }
    pub fn wait_for_arrival(&self, timeout: Duration) -> bool {
        let (lock, cv) = &*self.state;
        let state = lock.lock().unwrap();
        cv.wait_timeout_while(state, timeout, |s| s.0 == 0)
            .unwrap()
            .0
            .0
            > 0
    }
    pub fn release(&self) {
        let (lock, cv) = &*self.state;
        lock.lock().unwrap().1 = true;
        cv.notify_all();
    }
}

type Assets = HashMap<(String, String), (Vec<u8>, Vec<u8>)>;

#[derive(Default)]
struct State {
    tags: HashMap<(String, String), Assets>,
    tag_status: HashMap<(String, String), u16>,
    overrides: HashMap<String, VecDeque<SourceResponse>>,
    collections: HashMap<String, Vec<CollectionPage>>,
    requests: Vec<RecordedRequest>,
    errors: Vec<String>,
}

/// Owns HTTP and HTTPS endpoints and all their worker threads.
pub struct FixtureReleaseSource {
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
    pub http_base: String,
    pub https_base: String,
}
impl FixtureReleaseSource {
    pub fn new() -> std::io::Result<Self> {
        Self::start(
            |listener| listener.set_nonblocking(true),
            thread::spawn,
            Arc::new(|| {}),
        )
    }

    fn start(
        setup: impl FnMut(&TcpListener) -> std::io::Result<()>,
        mut spawn: impl FnMut(Box<dyn FnOnce() + Send>) -> JoinHandle<()>,
        on_handshake: Arc<dyn Fn() + Send + Sync>,
    ) -> std::io::Result<Self> {
        let http = TcpListener::bind("127.0.0.1:0")?;
        let https = TcpListener::bind("127.0.0.1:0")?;
        let http_base = format!("http://{}", http.local_addr()?);
        let https_base = format!("https://{}", https.local_addr()?);
        setup_listeners([&http, &https], setup)?;
        let state = Arc::new(Mutex::new(State::default()));
        let stop = Arc::new(AtomicBool::new(false));
        // The fixture deliberately uses the same ring provider as the installer.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ServerConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(
                vec![CertificateDer::from(
                    include_bytes!("certs/server.der").to_vec(),
                )],
                PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
                    include_bytes!("certs/server-key.der").to_vec(),
                )),
            )
            .unwrap();
        let mut threads = Vec::new();
        for (listener, tls, base) in [
            (http, None, http_base.clone()),
            (https, Some(Arc::new(config)), https_base.clone()),
        ] {
            let state = state.clone();
            let stop = stop.clone();
            let on_handshake = on_handshake.clone();
            threads.push(spawn(Box::new(move || {
                let mut workers = Vec::new();
                while !stop.load(Ordering::SeqCst) {
                    match listener.accept() {
                        Ok((socket, _)) => {
                            let state = state.clone();
                            let stop = stop.clone();
                            let tls = tls.clone();
                            let on_handshake = on_handshake.clone();
                            let base = base.clone();
                            workers.push(thread::spawn(move || {
                                serve(socket, tls, &base, state, stop, &*on_handshake);
                            }));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5))
                        }
                        Err(_) => break,
                    }
                }
                for worker in workers {
                    let _ = worker.join();
                }
            })));
        }
        Ok(Self {
            state,
            stop,
            threads,
            http_base,
            https_base,
        })
    }
    /// Register a tag independently of its assets.
    pub fn add_tag(&self, repo: &str, version: &str) {
        self.state
            .lock()
            .unwrap()
            .tags
            .entry((repo.into(), version.into()))
            .or_default();
    }
    /// Override a tag lookup persistently, independently of its registered assets.
    pub fn set_tag_status(&self, repo: &str, version: &str, status: u16) {
        self.state
            .lock()
            .unwrap()
            .tag_status
            .insert((repo.into(), version.into()), status);
    }
    pub fn add_asset(
        &self,
        repo: &str,
        version: &str,
        executable: &str,
        target: &str,
        archive: Vec<u8>,
        checksum: Vec<u8>,
    ) {
        self.state
            .lock()
            .unwrap()
            .tags
            .entry((repo.into(), version.into()))
            .or_default()
            .insert((executable.into(), target.into()), (archive, checksum));
    }
    /// Serves `repo`'s release collection from `pages`, the first being page 1. Each page but
    /// the last links to the next on the endpoint that was asked, unless its headers are replaced.
    pub fn set_collection(&self, repo: &str, pages: Vec<CollectionPage>) {
        self.state
            .lock()
            .unwrap()
            .collections
            .insert(repo.into(), pages);
    }
    /// The request target of one collection page, the key its response overrides take.
    pub fn collection_path(repo: &str, page: u32) -> String {
        format!("/repos/{repo}/releases?per_page=100&page={page}")
    }
    /// Overrides the next responses to exactly `path`, in order.
    pub fn set_responses(&self, path: &str, responses: Vec<SourceResponse>) {
        self.state
            .lock()
            .unwrap()
            .overrides
            .insert(path.into(), responses.into());
    }
    pub fn requests(&self) -> Vec<RecordedRequest> {
        self.state.lock().unwrap().requests.clone()
    }
    /// Server-side transport failures, including their operation and error.
    pub fn errors(&self) -> Vec<String> {
        self.state.lock().unwrap().errors.clone()
    }
    pub fn count(&self, path: &str) -> usize {
        self.requests().iter().filter(|r| r.path == path).count()
    }
}

fn setup_listeners(
    listeners: [&TcpListener; 2],
    mut setup: impl FnMut(&TcpListener) -> std::io::Result<()>,
) -> std::io::Result<()> {
    for listener in listeners {
        setup(listener)?;
    }
    Ok(())
}
impl Drop for FixtureReleaseSource {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

fn serve(
    socket: TcpStream,
    tls: Option<Arc<rustls::ServerConfig>>,
    base: &str,
    state: Arc<Mutex<State>>,
    stop: Arc<AtomicBool>,
    on_handshake: &dyn Fn(),
) {
    let _ = socket.set_read_timeout(Some(Duration::from_millis(100)));
    // Short individual writes permit cancellation and an overall response deadline.
    let _ = socket.set_write_timeout(Some(Duration::from_millis(50)));
    if let Some(config) = tls {
        let mut connection = rustls::ServerConnection::new(config).unwrap();
        let mut socket = BoundedSocket {
            socket,
            stop: &stop,
            deadline: Instant::now() + REQUEST_BOUND,
            on_first_read: Some(on_handshake),
        };
        let start = Instant::now();
        while connection.is_handshaking()
            && !stop.load(Ordering::SeqCst)
            && start.elapsed() < REQUEST_BOUND
        {
            match connection.complete_io(&mut socket) {
                Ok(_) => {}
                Err(e) if transient(&e) => {}
                Err(e) => {
                    record_error(&state, format!("TLS handshake: {e:?}"));
                    return;
                }
            }
        }
        if connection.is_handshaking() {
            record_error(
                &state,
                format!(
                    "TLS handshake incomplete after {:?} (stopped: {})",
                    start.elapsed(),
                    stop.load(Ordering::SeqCst)
                ),
            );
            return;
        }
        socket.deadline = Instant::now() + REQUEST_BOUND;
        let mut stream = BoundedTls {
            stream: rustls::StreamOwned::new(connection, socket),
            writing: false,
        };
        respond(&mut stream, base, &state, &stop);
        if !stream.stream.conn.is_handshaking() && !stop.load(Ordering::SeqCst) {
            stream.stream.conn.send_close_notify();
            stream.stream.sock.deadline = Instant::now() + IO_BOUND;
            if let Err(e) = flush_response(&mut stream, &stop, Instant::now()) {
                record_error(&state, format!("TLS close_notify flush: {e:?}"));
            }
        }
        finish_socket(&mut stream.stream.sock.socket, &stop);
    } else {
        let mut stream = socket;
        respond(&mut stream, base, &state, &stop);
        finish_socket(&mut stream, &stop);
    }
}

// rustls may perform arbitrarily many successful socket operations inside one
// StreamOwned operation. Check cancellation and the operation deadline at the
// socket boundary rather than only after rustls returns.
struct BoundedSocket<'a> {
    socket: TcpStream,
    stop: &'a AtomicBool,
    deadline: Instant,
    on_first_read: Option<&'a dyn Fn()>,
}
impl BoundedSocket<'_> {
    fn check(&self) -> std::io::Result<()> {
        if self.stop.load(Ordering::SeqCst) || Instant::now() >= self.deadline {
            Err(std::io::ErrorKind::TimedOut.into())
        } else {
            Ok(())
        }
    }
}
impl Read for BoundedSocket<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.check()?;
        let result = self.socket.read(buf);
        if matches!(result, Ok(n) if n > 0)
            && let Some(callback) = self.on_first_read.take()
        {
            callback();
        }
        result
    }
}
impl Write for BoundedSocket<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.check()?;
        self.socket.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.check()?;
        self.socket.flush()
    }
}
struct BoundedTls<'a> {
    stream: rustls::StreamOwned<rustls::ServerConnection, BoundedSocket<'a>>,
    writing: bool,
}
impl Read for BoundedTls<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        self.stream.read(buf)
    }
}
impl Write for BoundedTls<'_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if !self.writing {
            self.stream.sock.deadline = Instant::now() + IO_BOUND;
            self.writing = true;
        }
        self.stream.write(buf)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        self.stream.flush()
    }
}
fn record_error(state: &Mutex<State>, error: String) {
    state.lock().unwrap().errors.push(error);
}

// Half-close first, then drain the peer. Closing a socket with unread input can
// send TCP RST and discard response bytes on some systems (notably Darwin).
fn finish_socket(socket: &mut TcpStream, stop: &AtomicBool) {
    let _ = socket.shutdown(Shutdown::Write);
    let _ = socket.set_read_timeout(Some(Duration::from_millis(25)));
    let start = Instant::now();
    let mut buf = [0; 4096];
    while !stop.load(Ordering::SeqCst) && start.elapsed() < Duration::from_millis(200) {
        match socket.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if transient(&e) => {}
            Err(_) => break,
        }
    }
}
fn respond(stream: &mut (impl Read + Write), base: &str, state: &Mutex<State>, stop: &AtomicBool) {
    let mut input = Vec::new();
    let mut byte = [0];
    let deadline = Instant::now() + REQUEST_BOUND;
    while input.len() < 16384
        && Instant::now() < deadline
        && !stop.load(Ordering::SeqCst)
        && !input.ends_with(b"\r\n\r\n")
    {
        match stream.read_exact(&mut byte) {
            Ok(()) => input.push(byte[0]),
            Err(e) if transient(&e) => continue,
            Err(e) => {
                record_error(
                    state,
                    format!("request read after {} bytes: {e:?}", input.len()),
                );
                return;
            }
        }
    }
    if !input.ends_with(b"\r\n\r\n") {
        record_error(
            state,
            format!(
                "request incomplete after {} bytes (stopped: {})",
                input.len(),
                stop.load(Ordering::SeqCst)
            ),
        );
        return;
    }
    let text = String::from_utf8_lossy(&input);
    let mut lines = text.split("\r\n");
    let Some(path) = lines.next().and_then(|l| l.split_whitespace().nth(1)) else {
        return;
    };
    let headers = lines
        .filter_map(|l| l.split_once(':'))
        .map(|(k, v)| (k.to_ascii_lowercase(), v.trim().to_string()))
        .collect();
    let (mut response, normal) = {
        let mut s = state.lock().unwrap();
        let route = Route::parse(path);
        let normal = lookup(&s, base, &route);
        s.requests.push(RecordedRequest {
            path: path.into(),
            headers,
            kind: route.kind(),
            repository: route.repository().map(str::to_owned),
            page: route.page(),
        });
        let response = s
            .overrides
            .get_mut(path)
            .and_then(VecDeque::pop_front)
            .unwrap_or(SourceResponse::Normal);
        (response, normal)
    };
    let (status, mut body, page_headers) = normal;
    let mut added = Vec::new();
    loop {
        match response {
            SourceResponse::Headers(headers, next) => {
                added.extend(headers);
                response = *next;
            }
            SourceResponse::Hold(ref hold, ref next) => {
                let (lock, cv) = &*hold.state;
                let mut s = lock.lock().unwrap();
                s.0 += 1;
                cv.notify_all();
                let start = Instant::now();
                while !s.1 && !stop.load(Ordering::SeqCst) && start.elapsed() < hold.lifetime {
                    s = cv
                        .wait_timeout(
                            s,
                            Duration::from_millis(25)
                                .min(hold.lifetime.saturating_sub(start.elapsed())),
                        )
                        .unwrap()
                        .0;
                }
                if !s.1 || stop.load(Ordering::SeqCst) {
                    return;
                }
                drop(s);
                response = *next.clone();
            }
            SourceResponse::Stall(duration) => {
                let head = format!(
                    "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n{}\r\n",
                    body.len(),
                    header_lines(page_headers, added),
                );
                if let Err(e) = write_response(stream, head.as_bytes(), &[], stop) {
                    record_error(state, format!("stall response for {path}: {e:?}"));
                    return;
                }
                let start = Instant::now();
                while start.elapsed() < duration && !stop.load(Ordering::SeqCst) {
                    thread::sleep(Duration::from_millis(10));
                }
                return;
            }
            _ => break,
        }
    }
    // A page's headers describe the page, so a response that serves none drops them.
    let page_headers = match response {
        SourceResponse::Status(_) | SourceResponse::RateLimit | SourceResponse::Redirect(_) => {
            Vec::new()
        }
        _ => page_headers,
    };
    let mut extra = header_lines(page_headers, added);
    let mut declared = None;
    let status = match response {
        SourceResponse::Normal => status,
        SourceResponse::Status(n) => {
            body.clear();
            n
        }
        SourceResponse::RateLimit => {
            body.clear();
            extra.push_str("x-ratelimit-remaining: 0\r\n");
            403
        }
        SourceResponse::Redirect(location) => {
            body.clear();
            extra.push_str(&format!("Location: {location}\r\n"));
            302
        }
        SourceResponse::Corrupt => {
            if body.is_empty() {
                body.push(1);
            } else {
                body[0] ^= 0xff;
            }
            status
        }
        SourceResponse::Truncate(n) => {
            declared = Some(body.len());
            body.truncate(n);
            status
        }
        SourceResponse::Hold(..) | SourceResponse::Stall(..) | SourceResponse::Headers(..) => {
            unreachable!()
        }
    };
    let head = format!(
        "HTTP/1.1 {status} Fixture\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
        declared.unwrap_or(body.len())
    );
    if let Err(e) = write_response(stream, head.as_bytes(), &body, stop) {
        record_error(state, format!("response for {path}: {e:?}"));
    }
}

fn write_response(
    stream: &mut impl Write,
    head: &[u8],
    body: &[u8],
    stop: &AtomicBool,
) -> std::io::Result<()> {
    let start = Instant::now();
    for mut part in [head, body] {
        while !part.is_empty() && !stop.load(Ordering::SeqCst) && start.elapsed() < IO_BOUND {
            match stream.write(part) {
                Ok(0) => return Err(std::io::ErrorKind::WriteZero.into()),
                Ok(n) => part = &part[n..],
                Err(e) if transient(&e) => {}
                Err(e) => return Err(e),
            }
        }
        if !part.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "response write deadline or cancellation",
            ));
        }
    }
    flush_response(stream, stop, start)
}

fn transient(error: &std::io::Error) -> bool {
    matches!(
        error.kind(),
        std::io::ErrorKind::WouldBlock
            | std::io::ErrorKind::TimedOut
            | std::io::ErrorKind::Interrupted
    )
}

fn flush_response(
    stream: &mut impl Write,
    stop: &AtomicBool,
    start: Instant,
) -> std::io::Result<()> {
    while !stop.load(Ordering::SeqCst) && start.elapsed() < IO_BOUND {
        match stream.flush() {
            Ok(()) => return Ok(()),
            Err(e) if transient(&e) => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "response flush deadline or cancellation",
    ))
}
fn header_lines(page: Vec<(String, String)>, added: Vec<(String, String)>) -> String {
    page.iter()
        .filter(|(name, _)| !added.iter().any(|(n, _)| n.eq_ignore_ascii_case(name)))
        .chain(&added)
        .map(|(name, value)| format!("{name}: {value}\r\n"))
        .collect()
}

/// A request target read as a release route: what is recorded of it and what it is served from.
enum Route<'a> {
    Collection {
        repository: String,
        page: u32,
    },
    Tag {
        repository: String,
        version: &'a str,
    },
    /// An archive, or with `checksum` set its digest file.
    Download {
        repository: String,
        version: &'a str,
        archive: &'a str,
        checksum: bool,
    },
    Unmatched,
}

impl<'a> Route<'a> {
    fn parse(path: &'a str) -> Self {
        let segments: Vec<&str> = path.split('/').collect();
        let repository = |owner: &str, name: &str| format!("{owner}/{name}");
        match segments[..] {
            ["", "repos", owner, name, "releases", "tags", tag] => match tag.strip_prefix('v') {
                Some(version) => Self::Tag {
                    repository: repository(owner, name),
                    version,
                },
                None => Self::Unmatched,
            },
            ["", "repos", owner, name, query] => query
                .strip_prefix("releases?per_page=100&page=")
                .and_then(|page| page.parse().ok())
                .map_or(Self::Unmatched, |page| Self::Collection {
                    repository: repository(owner, name),
                    page,
                }),
            ["", owner, name, "releases", "download", tag, file] => {
                let (archive, checksum) = match file.strip_suffix(".sha256") {
                    Some(archive) => (archive, true),
                    None => (file, false),
                };
                match tag.strip_prefix('v') {
                    Some(version) if archive.ends_with(".tar.xz") => Self::Download {
                        repository: repository(owner, name),
                        version,
                        archive,
                        checksum,
                    },
                    _ => Self::Unmatched,
                }
            }
            _ => Self::Unmatched,
        }
    }

    fn kind(&self) -> RequestKind {
        match self {
            Self::Collection { .. } => RequestKind::Collection,
            Self::Tag { .. } => RequestKind::Tag,
            Self::Download { checksum: true, .. } => RequestKind::Checksum,
            Self::Download { .. } => RequestKind::Archive,
            Self::Unmatched => RequestKind::Unmatched,
        }
    }

    fn repository(&self) -> Option<&str> {
        match self {
            Self::Collection { repository, .. }
            | Self::Tag { repository, .. }
            | Self::Download { repository, .. } => Some(repository),
            Self::Unmatched => None,
        }
    }

    fn page(&self) -> Option<u32> {
        match self {
            Self::Collection { page, .. } => Some(*page),
            _ => None,
        }
    }
}

/// The status, body and headers a request gets with no override.
type Answer = (u16, Vec<u8>, Vec<(String, String)>);

fn lookup(s: &State, base: &str, route: &Route) -> Answer {
    let answer = |status, body| (status, body, Vec::new());
    let missing = || answer(404, Vec::new());
    let release = |repository: &str, version: &str| (repository.to_owned(), version.to_owned());
    match *route {
        Route::Collection {
            ref repository,
            page,
        } => collection(s, base, repository, page).unwrap_or_else(missing),
        Route::Tag {
            ref repository,
            version,
        } => {
            let key = release(repository, version);
            match s.tag_status.get(&key) {
                Some(&200) => answer(200, b"{}".to_vec()),
                Some(&status) => answer(status, Vec::new()),
                None if s.tags.contains_key(&key) => answer(200, b"{}".to_vec()),
                None => missing(),
            }
        }
        Route::Download {
            ref repository,
            version,
            archive,
            checksum,
        } => s
            .tags
            .get(&release(repository, version))
            .and_then(|assets| {
                assets.iter().find(|((executable, target), _)| {
                    archive == format!("{executable}-{target}.tar.xz")
                })
            })
            .map_or_else(missing, |(_, (bytes, sum))| {
                answer(200, if checksum { sum } else { bytes }.clone())
            }),
        Route::Unmatched => missing(),
    }
}

fn collection(s: &State, base: &str, repository: &str, number: u32) -> Option<Answer> {
    let pages = s.collections.get(repository)?;
    let index = usize::try_from(number).ok()?.checked_sub(1)?;
    let page = pages.get(index)?;
    let headers = page.headers.clone().unwrap_or_else(|| {
        if index + 1 == pages.len() {
            return Vec::new();
        }
        let next = FixtureReleaseSource::collection_path(repository, number + 1);
        vec![("Link".into(), format!("<{base}{next}>; rel=\"next\""))]
    });
    Some((200, page.body.clone(), headers))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listener_setup_failure_precedes_thread_start() {
        let mut calls = 0;
        let mut spawned = 0;
        let result = FixtureReleaseSource::start(
            |listener| {
                calls += 1;
                if calls == 2 {
                    return Err(std::io::Error::other("injected setup failure"));
                }
                listener.set_nonblocking(true)
            },
            |task| {
                spawned += 1;
                thread::spawn(task)
            },
            Arc::new(|| {}),
        );
        assert!(result.is_err());
        assert_eq!(calls, 2);
        assert_eq!(spawned, 0);
    }

    #[test]
    fn trickling_tls_handshake_does_not_block_teardown() {
        let (accepted_tx, accepted_rx) = std::sync::mpsc::channel();
        let source = FixtureReleaseSource::start(
            |listener| listener.set_nonblocking(true),
            thread::spawn,
            Arc::new(move || {
                accepted_tx.send(()).unwrap();
            }),
        )
        .unwrap();
        let mut socket =
            TcpStream::connect(source.https_base.strip_prefix("https://").unwrap()).unwrap();
        socket.write_all(&[22, 3, 3, 0x40, 0]).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let client = thread::spawn(move || {
            for i in 0..200 {
                if socket.write_all(&[0]).is_err() {
                    break;
                }
                if i == 0 {
                    tx.send(()).unwrap();
                }
                thread::sleep(Duration::from_millis(10));
            }
        });
        rx.recv_timeout(Duration::from_secs(1)).unwrap();
        accepted_rx.recv_timeout(Duration::from_secs(1)).unwrap();
        let start = Instant::now();
        drop(source);
        assert!(start.elapsed() < Duration::from_secs(1));
        client.join().unwrap();
    }

    fn get(base: &str, path: &str) -> Vec<u8> {
        let mut stream = TcpStream::connect(base.strip_prefix("http://").unwrap()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        write!(
            stream,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Test: value\r\n\r\n"
        )
        .unwrap();
        let mut bytes = Vec::new();
        if let Err(error) = stream.read_to_end(&mut bytes) {
            panic!("HTTP {path}: {error}; received {bytes:?}");
        }
        bytes
    }
    #[test]
    fn catalog_sequences_and_recording() {
        let source = FixtureReleaseSource::new().unwrap();
        source.add_tag("official/fleet", "1");
        source.add_asset(
            "official/fleet",
            "1",
            "hub",
            "target",
            b"hub".to_vec(),
            b"sum".to_vec(),
        );
        source.add_asset(
            "official/fleet",
            "1",
            "runner",
            "target",
            b"runner".to_vec(),
            b"sum2".to_vec(),
        );
        source.add_asset(
            "fork/fleet",
            "1",
            "hub",
            "target",
            b"fork".to_vec(),
            b"forksum".to_vec(),
        );
        let tag = "/repos/official/fleet/releases/tags/v1";
        let path = "/official/fleet/releases/download/v1/hub-target.tar.xz";
        assert!(get(&source.http_base, tag).starts_with(b"HTTP/1.1 200"));
        assert!(
            get(&source.http_base, "/repos/official/fleet/releases/tags/v2")
                .starts_with(b"HTTP/1.1 404")
        );
        assert!(
            get(
                &source.http_base,
                "/official/fleet/releases/download/v1/hub-other.tar.xz"
            )
            .starts_with(b"HTTP/1.1 404")
        );
        source.set_responses(
            path,
            vec![SourceResponse::RateLimit, SourceResponse::Normal],
        );
        assert!(
            get(&source.http_base, path)
                .windows(24)
                .any(|w| w == b"x-ratelimit-remaining: 0")
        );
        assert!(get(&source.http_base, path).ends_with(b"hub"));
        assert!(
            get(
                &source.http_base,
                "/fork/fleet/releases/download/v1/hub-target.tar.xz"
            )
            .ends_with(b"fork")
        );
        assert!(
            get(
                &source.http_base,
                "/official/fleet/releases/download/v1/runner-target.tar.xz"
            )
            .ends_with(b"runner")
        );
        assert_eq!(source.count(path), 2);
        assert!(
            source
                .requests()
                .iter()
                .any(|r| r.headers.contains(&("x-test".into(), "value".into())))
        );
    }
    #[test]
    fn faults_and_hold_are_bounded() {
        let source = FixtureReleaseSource::new().unwrap();
        source.add_asset("a/b", "1", "exe", "t", b"abcdef".to_vec(), vec![]);
        let path = "/a/b/releases/download/v1/exe-t.tar.xz";
        source.set_responses(
            path,
            vec![
                SourceResponse::Corrupt,
                SourceResponse::Truncate(2),
                SourceResponse::Redirect("http://example.com/".into()),
                SourceResponse::Stall(Duration::from_millis(30)),
            ],
        );
        assert!(!get(&source.http_base, path).ends_with(b"abcdef"));
        let truncated = get(&source.http_base, path);
        assert!(truncated.ends_with(b"ab"));
        assert!(truncated.windows(17).any(|w| w == b"Content-Length: 6"));
        assert!(
            get(&source.http_base, path)
                .windows(28)
                .any(|w| w == b"Location: http://example.com")
        );
        assert!(get(&source.http_base, path).ends_with(b"\r\n\r\n"));
        let hold = Hold::default();
        source.set_responses(
            path,
            vec![SourceResponse::Hold(
                hold.clone(),
                Box::new(SourceResponse::Corrupt),
            )],
        );
        let base = source.http_base.clone();
        let client = thread::spawn(move || get(&base, path));
        assert!(hold.wait_for_arrival(Duration::from_secs(1)));
        hold.release();
        assert!(!client.join().unwrap().ends_with(b"abcdef"));
        let hold = Hold::default();
        source.set_responses(
            path,
            vec![SourceResponse::Hold(
                hold.clone(),
                Box::new(SourceResponse::Normal),
            )],
        );
        let base = source.http_base.clone();
        let client = thread::spawn(move || get(&base, path));
        assert!(hold.wait_for_arrival(Duration::from_secs(1)));
        let start = Instant::now();
        drop(source);
        assert!(start.elapsed() < Duration::from_secs(1));
        let _ = client.join();
    }
    #[derive(Debug)]
    enum TlsFailure {
        Handshake(std::io::Error),
        Request(std::io::Error),
        Read(std::io::Error, Vec<u8>),
    }
    fn tls_get(
        source: &FixtureReleaseSource,
        path: &str,
        trusted: bool,
    ) -> Result<Vec<u8>, TlsFailure> {
        use rustls::pki_types::pem::PemObject;
        let mut roots = rustls::RootCertStore::empty();
        if trusted {
            let cert = CertificateDer::from_pem_slice(FIXTURE_CA).unwrap();
            assert_eq!(cert.as_ref(), include_bytes!("certs/ca.der"));
            roots.add(cert).unwrap();
        }
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let config = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        let host = source
            .https_base
            .strip_prefix("https://")
            .unwrap()
            .split(':')
            .next()
            .unwrap();
        let mut conn =
            rustls::ClientConnection::new(Arc::new(config), host.to_owned().try_into().unwrap())
                .unwrap();
        let mut socket =
            TcpStream::connect(source.https_base.strip_prefix("https://").unwrap()).unwrap();
        socket.set_read_timeout(Some(IO_BOUND)).unwrap();
        socket.set_write_timeout(Some(IO_BOUND)).unwrap();
        while conn.is_handshaking() {
            conn.complete_io(&mut socket)
                .map_err(TlsFailure::Handshake)?;
        }
        let mut stream = rustls::StreamOwned::new(conn, socket);
        // Extra input exercises teardown with unread request bytes.
        stream
            .write_all(
                format!("GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\nextra input").as_bytes(),
            )
            .map_err(TlsFailure::Request)?;
        let mut out = Vec::new();
        if let Err(error) = stream.read_to_end(&mut out) {
            return Err(TlsFailure::Read(error, out));
        }
        Ok(out)
    }

    #[test]
    fn tls_trust_and_redirect_chain() {
        let source = FixtureReleaseSource::new().unwrap();
        source.add_tag("a/b", "1");
        let tag = "/repos/a/b/releases/tags/v1";
        let trusted = tls_get(&source, tag, true).unwrap_or_else(|failure| match failure {
            TlsFailure::Handshake(e) => panic!("trusted TLS handshake/certificate failed: {e:?}; server: {:?}", source.errors()),
            TlsFailure::Request(e) => panic!("trusted TLS request write failed: {e:?}; server: {:?}", source.errors()),
            TlsFailure::Read(e, partial) => {
                panic!("trusted TLS response read failed: {e:?}; partial response: {partial:?}; requests: {:?}; server: {:?}", source.requests(), source.errors())
            }
        });
        assert!(
            trusted.starts_with(b"HTTP/1.1 200"),
            "TLS response: {trusted:?}; server errors: {:?}",
            source.errors()
        );
        assert_eq!(body(&trusted), b"{}");
        match tls_get(&source, tag, false) {
            Err(TlsFailure::Handshake(error)) => {
                let tls = error
                    .get_ref()
                    .and_then(|e| e.downcast_ref::<rustls::Error>());
                assert!(
                    matches!(
                        tls,
                        Some(rustls::Error::InvalidCertificate(
                            rustls::CertificateError::UnknownIssuer
                        ))
                    ),
                    "expected untrusted CA, got {error:?}"
                );
            }
            other => panic!("expected untrusted CA handshake error, got {other:?}"),
        }
        for n in 0..6 {
            let path = format!("/redirect{n}");
            source.set_responses(
                &path,
                vec![SourceResponse::Redirect(format!("/redirect{}", n + 1))],
            );
            let response = get(&source.http_base, &path);
            assert!(response.starts_with(b"HTTP/1.1 302"));
        }
        for location in [
            source.https_base.clone(),
            source.http_base.clone(),
            "http://example.com".to_string(),
        ] {
            source.set_responses(
                "/redirect",
                vec![SourceResponse::Redirect(location.clone())],
            );
            assert!(
                String::from_utf8(get(&source.http_base, "/redirect"))
                    .unwrap()
                    .contains(&format!("Location: {location}"))
            );
        }
    }
    fn body(response: &[u8]) -> &[u8] {
        let end = response.windows(4).position(|w| w == b"\r\n\r\n").unwrap() + 4;
        &response[end..]
    }
    fn assert_recorded(source: &FixtureReleaseSource, path: &str, count: usize) {
        let records: Vec<_> = source
            .requests()
            .into_iter()
            .filter(|r| r.path == path)
            .collect();
        assert_eq!(records.len(), count, "{path}");
        for record in records {
            assert!(record.headers.contains(&("x-test".into(), "value".into())));
            assert!(
                record
                    .headers
                    .contains(&("host".into(), "localhost".into()))
            );
        }
    }
    #[test]
    fn repository_checksums_tag_availability_and_independent_sequences() {
        let source = FixtureReleaseSource::new().unwrap();
        for (repo, data, checksum) in [
            (
                "official/fleet",
                b"official".as_slice(),
                b"official-sum".as_slice(),
            ),
            ("fork/fleet", b"fork".as_slice(), b"fork-sum".as_slice()),
        ] {
            source.add_asset(repo, "1", "hub", "target", data.to_vec(), checksum.to_vec());
        }
        source.set_tag_status("fork/fleet", "1", 404);
        let official = "/official/fleet/releases/download/v1/hub-target.tar.xz";
        let fork = "/fork/fleet/releases/download/v1/hub-target.tar.xz";
        let official_tag = "/repos/official/fleet/releases/tags/v1";
        let fork_tag = "/repos/fork/fleet/releases/tags/v1";
        source.set_responses(
            official,
            vec![SourceResponse::Status(503), SourceResponse::Normal],
        );
        for (path, expected) in [
            (format!("{official}.sha256"), b"official-sum".as_slice()),
            (format!("{fork}.sha256"), b"fork-sum".as_slice()),
        ] {
            let result = get(&source.http_base, &path);
            assert!(result.starts_with(b"HTTP/1.1 200"));
            assert_eq!(body(&result), expected);
            assert_recorded(&source, &path, 1);
        }
        assert!(get(&source.http_base, official_tag).starts_with(b"HTTP/1.1 200"));
        assert!(get(&source.http_base, fork_tag).starts_with(b"HTTP/1.1 404"));
        assert_eq!(body(&get(&source.http_base, fork)), b"fork");
        assert!(get(&source.http_base, official).starts_with(b"HTTP/1.1 503"));
        // Neither an API request nor a different asset consumes the second response.
        assert!(get(&source.http_base, fork_tag).starts_with(b"HTTP/1.1 404"));
        assert_eq!(body(&get(&source.http_base, fork)), b"fork");
        let result = get(&source.http_base, official);
        assert!(result.starts_with(b"HTTP/1.1 200"));
        assert_eq!(body(&result), b"official");
        let fallback = get(&source.http_base, official);
        assert!(fallback.starts_with(b"HTTP/1.1 200"));
        assert_eq!(body(&fallback), b"official");
        assert_recorded(&source, official, 3);
        assert_recorded(&source, fork, 2);
        assert_recorded(&source, official_tag, 1);
        assert_recorded(&source, fork_tag, 2);
    }
    #[test]
    fn archive_corruption_differs_from_advertised_digest() {
        use crate::{ArchiveVariant, build_fixture_archive};
        use sha2::{Digest, Sha256};
        let fixture =
            build_fixture_archive("hub", "target", b"executable", ArchiveVariant::Valid).unwrap();
        let source = FixtureReleaseSource::new().unwrap();
        source.add_asset(
            "a/b",
            "1",
            "hub",
            "target",
            fixture.archive.clone(),
            fixture.checksum.clone(),
        );
        let path = "/a/b/releases/download/v1/hub-target.tar.xz";
        let checksum_path = format!("{path}.sha256");
        let checksum = get(&source.http_base, &checksum_path);
        assert!(checksum.starts_with(b"HTTP/1.1 200"));
        assert_eq!(body(&checksum), fixture.checksum);
        let original = format!("{:x}", Sha256::digest(&fixture.archive));
        assert_eq!(&body(&checksum)[..64], original.as_bytes());
        source.set_responses(path, vec![SourceResponse::Corrupt]);
        let damaged = get(&source.http_base, path);
        assert!(damaged.starts_with(b"HTTP/1.1 200"));
        assert_ne!(
            format!("{:x}", Sha256::digest(body(&damaged))).as_bytes(),
            &body(&checksum)[..64]
        );
        assert_recorded(&source, path, 1);
        assert_recorded(&source, &checksum_path, 1);
    }
    #[test]
    fn held_connection_allows_other_requests_and_has_deadline() {
        use std::sync::mpsc;
        let source = FixtureReleaseSource::new().unwrap();
        source.add_asset(
            "a/b",
            "1",
            "hub",
            "target",
            b"body".to_vec(),
            b"sum".to_vec(),
        );
        let path = "/a/b/releases/download/v1/hub-target.tar.xz";
        let tag = "/repos/a/b/releases/tags/v1";
        let hold = Hold::default();
        source.set_responses(
            path,
            vec![SourceResponse::Hold(
                hold.clone(),
                Box::new(SourceResponse::Status(503)),
            )],
        );
        let (tx, rx) = mpsc::channel();
        let base = source.http_base.clone();
        let client = thread::spawn(move || tx.send(get(&base, path)).unwrap());
        assert!(hold.wait_for_arrival(Duration::from_secs(1)));
        assert!(get(&source.http_base, tag).starts_with(b"HTTP/1.1 200"));
        assert!(rx.try_recv().is_err());
        hold.release();
        assert!(
            rx.recv_timeout(Duration::from_secs(1))
                .unwrap()
                .starts_with(b"HTTP/1.1 503")
        );
        client.join().unwrap();
        assert_recorded(&source, path, 1);
        assert_recorded(&source, tag, 1);
        let hold = Hold::default();
        source.set_responses(
            path,
            vec![SourceResponse::Hold(
                hold.clone(),
                Box::new(SourceResponse::Normal),
            )],
        );
        let base = source.http_base.clone();
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(base.strip_prefix("http://").unwrap()).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(4)))
                .unwrap();
            write!(
                stream,
                "GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Test: value\r\n\r\n"
            )
            .unwrap();
            let mut out = Vec::new();
            stream.read_to_end(&mut out).unwrap();
            out
        });
        assert!(hold.wait_for_arrival(Duration::from_secs(1)));
        let started = Instant::now();
        assert!(client.join().unwrap().is_empty());
        assert!(started.elapsed() < Duration::from_secs(3));
        assert_recorded(&source, path, 2);
    }
    #[test]
    fn stall_leaves_body_open_without_bytes() {
        let source = FixtureReleaseSource::new().unwrap();
        source.add_asset("a/b", "1", "hub", "target", b"body".to_vec(), vec![]);
        let path = "/a/b/releases/download/v1/hub-target.tar.xz";
        source.set_responses(path, vec![SourceResponse::Stall(Duration::from_secs(1))]);
        let mut socket =
            TcpStream::connect(source.http_base.strip_prefix("http://").unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(100)))
            .unwrap();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Test: value\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            socket.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        assert!(head.starts_with(b"HTTP/1.1 200"));
        assert!(head.windows(17).any(|w| w == b"Content-Length: 4"));
        assert_socket_timeout(&socket);
        assert_recorded(&source, path, 1);
    }
    #[test]
    fn redirect_locations_and_sixth_response() {
        let source = FixtureReleaseSource::new().unwrap();
        for (index, location) in [
            format!("{}/destination", source.https_base),
            format!("{}/destination", source.http_base),
            "http://example.com/destination".into(),
        ]
        .iter()
        .enumerate()
        {
            let path = format!("/location{index}");
            source.set_responses(&path, vec![SourceResponse::Redirect(location.clone())]);
            let response = get(&source.http_base, &path);
            assert!(response.starts_with(b"HTTP/1.1 302"));
            assert!(
                String::from_utf8(response)
                    .unwrap()
                    .contains(&format!("Location: {location}\r\n"))
            );
            assert_recorded(&source, &path, 1);
        }
        assert_eq!(source.count("/destination"), 0);
        for n in 0..6 {
            source.set_responses(
                &format!("/hop{n}"),
                vec![SourceResponse::Redirect(format!("/hop{}", n + 1))],
            );
        }
        // Request exactly the six responses; never contact an external redirect target.
        for n in 0..6 {
            let path = format!("/hop{n}");
            let response = get(&source.http_base, &path);
            assert!(response.starts_with(b"HTTP/1.1 302"));
            assert!(
                String::from_utf8(response)
                    .unwrap()
                    .contains(&format!("Location: /hop{}\r\n", n + 1))
            );
            assert_recorded(&source, &path, 1);
        }
        assert_eq!(source.count("/hop6"), 0);
    }

    #[track_caller]
    fn assert_socket_timeout(mut socket: &TcpStream) {
        let timeout = socket.read_timeout().unwrap().unwrap();
        let start = Instant::now();
        assert_read_timeout(&mut socket, |socket| {
            // A fresh full timeout after each signal can outlast the fixture.
            // Even at the deadline require a real timeout, not Interrupted.
            let remaining = timeout
                .saturating_sub(start.elapsed())
                .max(Duration::from_millis(1));
            socket.set_read_timeout(Some(remaining)).unwrap();
        });
        socket.set_read_timeout(Some(timeout)).unwrap();
    }

    #[track_caller]
    fn assert_read_timeout<R: Read>(reader: &mut R, retry: impl Fn(&mut R)) {
        let err = loop {
            let error = reader.read(&mut [0]).unwrap_err();
            if error.kind() != std::io::ErrorKind::Interrupted {
                break error;
            }
            retry(reader);
        };
        assert!(
            matches!(
                err.kind(),
                std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut
            ),
            "expected a read timeout, got {err:?}"
        );
    }

    #[test]
    fn timeout_check_retries_interrupted_read() {
        struct InterruptedOnce {
            reads: usize,
        }

        impl Read for InterruptedOnce {
            fn read(&mut self, _buf: &mut [u8]) -> std::io::Result<usize> {
                self.reads += 1;
                match self.reads {
                    1 => Err(std::io::ErrorKind::Interrupted.into()),
                    2 => Err(std::io::ErrorKind::TimedOut.into()),
                    _ => panic!("read again after timeout"),
                }
            }
        }

        let mut reader = InterruptedOnce { reads: 0 };
        assert_read_timeout(&mut reader, |reader| assert_eq!(reader.reads, 1));
        assert_eq!(reader.reads, 2);
    }

    #[test]
    fn long_stall_and_hold_honor_configured_lifetimes() {
        let source = FixtureReleaseSource::new().unwrap();
        source.add_asset("a/b", "1", "hub", "target", b"body".to_vec(), vec![]);
        let path = "/a/b/releases/download/v1/hub-target.tar.xz";
        source.set_responses(path, vec![SourceResponse::Stall(Duration::from_secs(4))]);
        let mut socket =
            TcpStream::connect(source.http_base.strip_prefix("http://").unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_millis(2200)))
            .unwrap();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Test: value\r\n\r\n"
        )
        .unwrap();
        let mut head = Vec::new();
        let mut byte = [0];
        while !head.ends_with(b"\r\n\r\n") {
            socket.read_exact(&mut byte).unwrap();
            head.push(byte[0]);
        }
        assert!(head.starts_with(b"HTTP/1.1 200"));
        assert_socket_timeout(&socket);
        let hold = Hold::new(Duration::from_secs(4));
        source.set_responses(
            path,
            vec![SourceResponse::Hold(
                hold.clone(),
                Box::new(SourceResponse::Normal),
            )],
        );
        let mut held =
            TcpStream::connect(source.http_base.strip_prefix("http://").unwrap()).unwrap();
        held.set_read_timeout(Some(Duration::from_millis(2200)))
            .unwrap();
        write!(
            held,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Test: value\r\n\r\n"
        )
        .unwrap();
        assert!(hold.wait_for_arrival(Duration::from_secs(1)));
        assert_socket_timeout(&held);
        hold.release();
        let mut response = Vec::new();
        held.read_to_end(&mut response).unwrap();
        assert!(response.starts_with(b"HTTP/1.1 200"));
        assert_eq!(body(&response), b"body");
        assert_recorded(&source, path, 2);
        let start = Instant::now();
        drop(source);
        assert!(start.elapsed() < Duration::from_secs(1));
    }
    #[test]
    fn nonreading_client_does_not_block_teardown() {
        let source = FixtureReleaseSource::new().unwrap();
        let path = "/a/b/releases/download/v1/hub-target.tar.xz";
        source.add_asset(
            "a/b",
            "1",
            "hub",
            "target",
            vec![42; 32 * 1024 * 1024],
            vec![],
        );
        let mut socket =
            TcpStream::connect(source.http_base.strip_prefix("http://").unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\nX-Test: value\r\n\r\n"
        )
        .unwrap();
        let mut byte = [0];
        socket.read_exact(&mut byte).unwrap();
        assert_eq!(byte[0], b'H');
        assert_recorded(&source, path, 1);
        let start = Instant::now();
        drop(source);
        assert!(start.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn partial_writes_and_transient_flush_are_completed() {
        struct Partial {
            bytes: Vec<u8>,
            flushes: usize,
        }
        impl Write for Partial {
            fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
                let count = bytes.len().min(2);
                self.bytes.extend_from_slice(&bytes[..count]);
                Ok(count)
            }
            fn flush(&mut self) -> std::io::Result<()> {
                self.flushes += 1;
                if self.flushes == 1 {
                    Err(std::io::ErrorKind::WouldBlock.into())
                } else if self.flushes == 2 {
                    Err(std::io::ErrorKind::TimedOut.into())
                } else {
                    Ok(())
                }
            }
        }
        let mut output = Partial {
            bytes: Vec::new(),
            flushes: 0,
        };
        write_response(&mut output, b"header", b"body", &AtomicBool::new(false)).unwrap();
        assert_eq!(output.bytes, b"headerbody");
        assert_eq!(output.flushes, 3);
    }

    #[test]
    fn request_read_retries_transient_errors() {
        struct TransientRequest {
            failures: usize,
            input: std::io::Cursor<Vec<u8>>,
            output: Vec<u8>,
        }
        impl Read for TransientRequest {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.failures > 0 {
                    self.failures -= 1;
                    return Err(if self.failures == 0 {
                        std::io::ErrorKind::TimedOut
                    } else {
                        std::io::ErrorKind::WouldBlock
                    }
                    .into());
                }
                self.input.read(buf)
            }
        }
        impl Write for TransientRequest {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.output.extend_from_slice(buf);
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let mut stream = TransientRequest {
            failures: 2,
            input: std::io::Cursor::new(
                b"GET /missing HTTP/1.1\r\nHost: localhost\r\n\r\n".to_vec(),
            ),
            output: Vec::new(),
        };
        let state = Mutex::new(State::default());
        respond(
            &mut stream,
            "http://fixture",
            &state,
            &AtomicBool::new(false),
        );
        assert!(
            stream.output.starts_with(b"HTTP/1.1 404"),
            "response: {:?}",
            stream.output
        );
        assert!(state.lock().unwrap().errors.is_empty());
    }

    #[test]
    fn truncated_response_survives_unread_client_input() {
        let source = FixtureReleaseSource::new().unwrap();
        let path = "/a/b/releases/download/v1/hub-target.tar.xz";
        source.add_asset("a/b", "1", "hub", "target", b"abcdef".to_vec(), vec![]);
        source.set_responses(path, vec![SourceResponse::Truncate(2)]);
        let mut socket =
            TcpStream::connect(source.http_base.strip_prefix("http://").unwrap()).unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(1)))
            .unwrap();
        write!(
            socket,
            "GET {path} HTTP/1.1\r\nHost: localhost\r\n\r\nextra input"
        )
        .unwrap();
        let mut response = Vec::new();
        if let Err(error) = socket.read_to_end(&mut response) {
            panic!("truncated response read: {error}; bytes: {response:?}");
        }
        assert!(
            response.starts_with(b"HTTP/1.1 200"),
            "response: {response:?}"
        );
        assert!(
            response.windows(17).any(|w| w == b"Content-Length: 6"),
            "response: {response:?}"
        );
        assert_eq!(body(&response), b"ab", "response: {response:?}");
    }

    fn head(response: &[u8]) -> String {
        let end = response.len() - body(response).len();
        String::from_utf8(response[..end].to_vec()).unwrap()
    }
    fn next_link(base: &str, repo: &str, page: u32) -> String {
        let path = FixtureReleaseSource::collection_path(repo, page);
        format!("Link: <{base}{path}>; rel=\"next\"\r\n")
    }
    fn versions(response: &[u8]) -> Vec<String> {
        let rows: serde_json::Value = serde_json::from_slice(body(response)).unwrap();
        rows.as_array()
            .unwrap()
            .iter()
            .map(|row| row["tag_name"].as_str().unwrap().to_owned())
            .collect()
    }
    fn page(tag: &str) -> CollectionPage {
        CollectionPage::rows(&[ReleaseRow::new(tag)])
    }

    #[test]
    fn a_release_row_takes_the_forge_shape() {
        let source = FixtureReleaseSource::new().unwrap();
        let mut row = ReleaseRow::new("v1.10.0")
            .uploaded("winter-hub", "t")
            .asset("notes", "new");
        row.prerelease = true;
        source.set_collection("a/b", vec![CollectionPage::rows(&[row])]);
        let response = get(
            &source.http_base,
            &FixtureReleaseSource::collection_path("a/b", 1),
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(body(&response)).unwrap(),
            serde_json::json!([{
                "tag_name": "v1.10.0",
                "draft": false,
                "prerelease": true,
                "assets": [
                    {"name": "winter-hub-t.tar.xz", "state": "uploaded"},
                    {"name": "winter-hub-t.tar.xz.sha256", "state": "uploaded"},
                    {"name": "notes", "state": "new"},
                ],
            }])
        );
    }

    #[test]
    fn pages_follow_their_registered_order_and_link_to_the_next() {
        let source = FixtureReleaseSource::new().unwrap();
        let path = |n| FixtureReleaseSource::collection_path("a/b", n);
        // Out of version order, with one page's content repeated.
        source.set_collection("a/b", vec![page("v1"), page("v3"), page("v3")]);
        for (number, tag) in [(1, "v1"), (2, "v3"), (3, "v3")] {
            let response = get(&source.http_base, &path(number));
            assert!(response.starts_with(b"HTTP/1.1 200"));
            assert_eq!(versions(&response), [tag], "page {number}");
            let link = next_link(&source.http_base, "a/b", number + 1);
            assert_eq!(head(&response).contains(&link), number < 3, "{number}");
            assert_eq!(head(&response).contains("Link:"), number < 3, "{number}");
        }
        for missing in [
            path(0),
            path(4),
            FixtureReleaseSource::collection_path("c/d", 1),
        ] {
            assert!(get(&source.http_base, &missing).starts_with(b"HTTP/1.1 404"));
        }
    }

    #[test]
    fn a_page_served_over_tls_links_to_the_tls_endpoint() {
        let source = FixtureReleaseSource::new().unwrap();
        source.set_collection("a/b", vec![page("v1"), page("v2")]);
        let first = FixtureReleaseSource::collection_path("a/b", 1);
        let response = tls_get(&source, &first, true).unwrap();
        assert!(head(&response).contains(&next_link(&source.https_base, "a/b", 2)));
    }

    #[test]
    fn a_stalled_page_sends_its_headers_and_no_body() {
        let source = FixtureReleaseSource::new().unwrap();
        source.set_collection("a/b", vec![page("v1"), page("v2")]);
        let first = FixtureReleaseSource::collection_path("a/b", 1);
        source.set_responses(
            &first,
            vec![SourceResponse::Headers(
                owned_headers(&[("X-Extra", "1")]),
                Box::new(SourceResponse::Stall(Duration::from_millis(30))),
            )],
        );
        let response = get(&source.http_base, &first);
        assert!(response.starts_with(b"HTTP/1.1 200"));
        assert!(head(&response).contains(&next_link(&source.http_base, "a/b", 2)));
        assert!(head(&response).contains("X-Extra: 1\r\n"));
        assert!(body(&response).is_empty());
    }

    #[test]
    fn page_headers_are_replaced_by_the_page_or_by_an_override() {
        let source = FixtureReleaseSource::new().unwrap();
        let path = |n| FixtureReleaseSource::collection_path("a/b", n);
        let skipping = "<http://127.0.0.1:1/x?page=3>; rel=\"next\"";
        source.set_collection(
            "a/b",
            vec![
                page("v1").with_headers(&[("Link", skipping)]),
                page("v2").with_headers(&[]),
                page("v3"),
            ],
        );
        let response = get(&source.http_base, &path(1));
        assert!(head(&response).contains(&format!("Link: {skipping}\r\n")));
        assert_eq!(head(&response).matches("Link:").count(), 1);
        assert!(!head(&get(&source.http_base, &path(2))).contains("Link:"));
        source.set_responses(
            &path(1),
            vec![SourceResponse::Headers(
                owned_headers(&[("link", "bad"), ("X-Extra", "1")]),
                Box::new(SourceResponse::Normal),
            )],
        );
        let response = get(&source.http_base, &path(1));
        assert!(head(&response).contains("link: bad\r\nX-Extra: 1\r\n"));
        assert!(!head(&response).contains(skipping));
        assert_eq!(versions(&response), ["v1"]);
    }

    #[test]
    fn a_page_fails_once_per_override_and_then_serves_normally() {
        let source = FixtureReleaseSource::new().unwrap();
        let first = FixtureReleaseSource::collection_path("a/b", 1);
        // Page 1 is nonterminal, so serving it sends a default `Link`.
        source.set_collection(
            "a/b",
            vec![page("v2"), CollectionPage::raw(&b"not json"[..])],
        );
        source.set_responses(
            &first,
            vec![
                SourceResponse::Status(503),
                SourceResponse::RateLimit,
                SourceResponse::Redirect("/elsewhere".into()),
                SourceResponse::Corrupt,
            ],
        );
        let status = get(&source.http_base, &first);
        assert!(status.starts_with(b"HTTP/1.1 503"));
        assert!(!head(&status).contains("Link:"));
        let limited = get(&source.http_base, &first);
        assert!(head(&limited).contains("x-ratelimit-remaining: 0"));
        assert!(!head(&limited).contains("Link:"));
        let redirect = get(&source.http_base, &first);
        assert!(redirect.starts_with(b"HTTP/1.1 302"));
        assert!(!head(&redirect).contains("Link:"));
        let corrupt = get(&source.http_base, &first);
        assert!(serde_json::from_slice::<serde_json::Value>(body(&corrupt)).is_err());
        assert_eq!(versions(&get(&source.http_base, &first)), ["v2"]);
        let second = FixtureReleaseSource::collection_path("a/b", 2);
        assert_eq!(body(&get(&source.http_base, &second)), b"not json");
    }

    #[test]
    fn a_held_page_waits_for_release_while_others_are_served() {
        let source = FixtureReleaseSource::new().unwrap();
        let path = FixtureReleaseSource::collection_path("a/b", 1);
        source.set_collection("a/b", vec![page("v1"), page("v2")]);
        let held = |hold: &Hold| {
            vec![SourceResponse::Hold(
                hold.clone(),
                Box::new(SourceResponse::Normal),
            )]
        };
        let hold = Hold::new(Duration::from_secs(5));
        source.set_responses(&path, held(&hold));
        let (tx, rx) = std::sync::mpsc::channel();
        let (base, target) = (source.http_base.clone(), path.clone());
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect(base.strip_prefix("http://").unwrap()).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            write!(stream, "GET {target} HTTP/1.1\r\n\r\n").unwrap();
            let mut out = Vec::new();
            stream.read_to_end(&mut out).unwrap();
            tx.send(out).unwrap();
        });
        assert!(hold.wait_for_arrival(Duration::from_secs(1)));
        // Recorded while still held.
        assert_eq!(source.count(&path), 1);
        let other = FixtureReleaseSource::collection_path("a/b", 2);
        assert_eq!(versions(&get(&source.http_base, &other)), ["v2"]);
        assert!(rx.try_recv().is_err());
        hold.release();
        let response = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(versions(&response), ["v1"]);
        client.join().unwrap();

        let hold = Hold::new(Duration::from_millis(100));
        source.set_responses(&path, held(&hold));
        assert!(get(&source.http_base, &path).is_empty());
    }

    #[test]
    fn every_request_is_recorded_with_its_route() {
        let source = FixtureReleaseSource::new().unwrap();
        let archive = "/a/b/releases/download/v1/hub-t.tar.xz";
        let checksum = format!("{archive}.sha256");
        let collection = FixtureReleaseSource::collection_path("a/b", 7);
        let repo = Some("a/b");
        let cases = [
            (collection.as_str(), RequestKind::Collection, repo, Some(7)),
            ("/repos/a/b/releases/tags/v1", RequestKind::Tag, repo, None),
            (checksum.as_str(), RequestKind::Checksum, repo, None),
            (archive, RequestKind::Archive, repo, None),
            ("/missing", RequestKind::Unmatched, None, None),
            (
                "/repos/a/b/releases?per_page=50&page=1",
                RequestKind::Unmatched,
                None,
                None,
            ),
            (
                "/a/b/releases/download/v1/notes.txt",
                RequestKind::Unmatched,
                None,
                None,
            ),
        ];
        for (path, ..) in cases {
            assert!(get(&source.http_base, path).starts_with(b"HTTP/1.1 404"));
        }
        let requests = source.requests();
        assert_eq!(requests.len(), cases.len());
        for (request, (path, kind, repository, page)) in requests.iter().zip(cases) {
            assert_eq!(request.path, path);
            assert_eq!(request.kind, kind, "{path}");
            assert_eq!(request.repository.as_deref(), repository, "{path}");
            assert_eq!(request.page, page, "{path}");
            assert!(request.headers.contains(&("x-test".into(), "value".into())));
        }
    }

    #[test]
    fn official_and_fork_repositories_stay_distinct() {
        let source = FixtureReleaseSource::new().unwrap();
        for (repo, latest, bytes) in [
            ("official/fleet", "v1.0.0", &b"official"[..]),
            ("fork/fleet", "v2.0.0", &b"fork"[..]),
        ] {
            source.set_collection(repo, vec![page(latest)]);
            source.add_asset(repo, "1.0.0", "hub", "t", bytes.to_vec(), vec![]);
        }
        for (repo, latest, bytes) in [
            ("official/fleet", "v1.0.0", &b"official"[..]),
            ("fork/fleet", "v2.0.0", &b"fork"[..]),
        ] {
            let listing = get(
                &source.http_base,
                &FixtureReleaseSource::collection_path(repo, 1),
            );
            assert_eq!(versions(&listing), [latest]);
            let path = format!("/{repo}/releases/download/v1.0.0/hub-t.tar.xz");
            assert_eq!(body(&get(&source.http_base, &path)), bytes);
        }
        let attributed: Vec<_> = source
            .requests()
            .into_iter()
            .map(|r| (r.kind, r.repository.unwrap()))
            .collect();
        assert_eq!(
            attributed,
            [
                (RequestKind::Collection, "official/fleet".to_owned()),
                (RequestKind::Archive, "official/fleet".to_owned()),
                (RequestKind::Collection, "fork/fleet".to_owned()),
                (RequestKind::Archive, "fork/fleet".to_owned()),
            ]
        );
    }
}
