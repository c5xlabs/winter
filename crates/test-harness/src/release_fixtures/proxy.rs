//! A confined CONNECT proxy for loopback fixture servers.
use std::io::{self, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const BOUND: Duration = Duration::from_secs(5);
const DEFAULT_TUNNEL_LIFETIME: Duration = Duration::from_secs(60);
const CONNECT_BOUND: Duration = Duration::from_millis(200);

/// Owns a loopback proxy. Only exact, explicitly allowed loopback addresses can be reached.
pub struct FixtureConnectProxy {
    pub address: SocketAddr,
    authorities: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl FixtureConnectProxy {
    pub fn new(upstreams: Vec<SocketAddr>) -> io::Result<Self> {
        Self::with_tunnel_lifetime(upstreams, DEFAULT_TUNNEL_LIFETIME)
    }

    /// Limit each established tunnel to a nonzero lifetime; dropping the proxy stops it sooner.
    pub fn with_tunnel_lifetime(
        upstreams: Vec<SocketAddr>,
        lifetime: Duration,
    ) -> io::Result<Self> {
        if lifetime.is_zero() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "tunnel lifetime must be nonzero",
            ));
        }
        if upstreams.iter().any(|address| !address.ip().is_loopback()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "upstreams must be loopback",
            ));
        }
        let listener = TcpListener::bind("127.0.0.1:0")?;
        listener.set_nonblocking(true)?;
        let address = listener.local_addr()?;
        let authorities = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let log = authorities.clone();
        let stopping = stop.clone();
        let thread = thread::spawn(move || {
            let mut workers = Vec::new();
            while !stopping.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let upstreams = upstreams.clone();
                        let log = log.clone();
                        let stop = stopping.clone();
                        workers.push(thread::spawn(move || {
                            serve(stream, &upstreams, &log, &stop, lifetime)
                        }));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5))
                    }
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            for worker in workers {
                let _ = worker.join();
            }
        });
        Ok(Self {
            address,
            authorities,
            stop,
            thread: Some(thread),
        })
    }

    /// Requested CONNECT authorities, including rejected destinations.
    pub fn authorities(&self) -> Vec<String> {
        self.authorities.lock().unwrap().clone()
    }
}

impl Drop for FixtureConnectProxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn serve(
    mut client: TcpStream,
    upstreams: &[SocketAddr],
    log: &Mutex<Vec<String>>,
    stop: &AtomicBool,
    lifetime: Duration,
) {
    let deadline = Instant::now() + BOUND;
    let _ = client.set_nonblocking(true);
    let Some(header) = read_header(&mut client, deadline, stop) else {
        return;
    };
    let Ok(text) = std::str::from_utf8(&header) else {
        return;
    };
    let Some(line) = text.lines().next() else {
        return;
    };
    let mut parts = line.split_whitespace();
    if parts.next() != Some("CONNECT") {
        return;
    }
    let Some(authority) = parts.next() else {
        return;
    };
    log.lock().unwrap().push(authority.to_owned());
    let destination = authority
        .parse::<SocketAddr>()
        .ok()
        .filter(|addr| upstreams.contains(addr));
    let Some(destination) = destination else {
        let _ = write_response(
            &mut client,
            b"HTTP/1.1 403 Forbidden\r\n\r\n",
            deadline,
            stop,
        );
        return;
    };
    let Ok(mut upstream) = TcpStream::connect_timeout(&destination, CONNECT_BOUND) else {
        return;
    };
    let _ = upstream.set_nonblocking(true);
    if !write_response(
        &mut client,
        b"HTTP/1.1 200 Connection Established\r\n\r\n",
        deadline,
        stop,
    ) {
        return;
    }
    // Each direction has a fixed-size pending buffer and the whole tunnel has a deadline.
    let mut a = Vec::new();
    let mut b = Vec::new();
    let mut client_eof = false;
    let mut upstream_eof = false;
    let started = Instant::now();
    while started.elapsed() < lifetime && !stop.load(Ordering::Relaxed) {
        if !transfer(&mut client, &mut upstream, &mut a, &mut client_eof)
            || !transfer(&mut upstream, &mut client, &mut b, &mut upstream_eof)
        {
            break;
        }
        if client_eof && upstream_eof {
            break;
        }
        thread::sleep(Duration::from_millis(2));
    }
}

fn read_header(client: &mut impl Read, deadline: Instant, stop: &AtomicBool) -> Option<Vec<u8>> {
    // Read one byte at a time so bytes following the header stay in the tunnel.
    let mut header = Vec::new();
    while header.len() < 8192 && Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
        let mut byte = [0];
        match client.read(&mut byte) {
            Ok(0) => return None,
            Ok(_) => {
                header.push(byte[0]);
                if header.ends_with(b"\r\n\r\n") {
                    return Some(header);
                }
            }
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    None
}

fn write_response(
    client: &mut impl Write,
    mut response: &[u8],
    deadline: Instant,
    stop: &AtomicBool,
) -> bool {
    while !response.is_empty() && Instant::now() < deadline && !stop.load(Ordering::Relaxed) {
        match client.write(response) {
            Ok(0) => return false,
            Ok(n) => response = &response[n..],
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(2))
            }
            Err(_) => return false,
        }
    }
    response.is_empty()
}

fn transfer(
    from: &mut TcpStream,
    to: &mut TcpStream,
    pending: &mut Vec<u8>,
    eof: &mut bool,
) -> bool {
    if pending.is_empty() && !*eof {
        let mut buffer = [0; 16384];
        match from.read(&mut buffer) {
            Ok(0) => {
                *eof = true;
                let _ = to.shutdown(Shutdown::Write);
            }
            Ok(n) => pending.extend_from_slice(&buffer[..n]),
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return false,
        }
    }
    if !pending.is_empty() {
        match to.write(pending) {
            Ok(0) => return false,
            Ok(n) => {
                pending.drain(..n);
            }
            Err(e)
                if matches!(
                    e.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_retry(
        reader: &mut impl Read,
        buffer: &mut [u8],
        deadline: Instant,
    ) -> io::Result<usize> {
        loop {
            if Instant::now() >= deadline {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match reader.read(buffer) {
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                result => return result,
            }
        }
    }

    #[test]
    fn interrupted_io_is_retried() {
        struct InterruptedOnce(bool, &'static [u8]);
        impl Read for InterruptedOnce {
            fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                self.1.read(buffer)
            }
        }
        impl Write for InterruptedOnce {
            fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    return Err(io::ErrorKind::Interrupted.into());
                }
                Ok(buffer.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }
        assert_eq!(
            read_header(
                &mut InterruptedOnce(false, b"CONNECT 127.0.0.1:1 HTTP/1.1\r\n\r\n"),
                Instant::now() + BOUND,
                &AtomicBool::new(false),
            ),
            Some(b"CONNECT 127.0.0.1:1 HTTP/1.1\r\n\r\n".to_vec())
        );
        assert!(write_response(
            &mut InterruptedOnce(false, b""),
            b"response",
            Instant::now() + BOUND,
            &AtomicBool::new(false)
        ));
    }

    #[test]
    fn rejects_non_loopback_upstreams() {
        for address in ["192.0.2.1:443", "[2001:db8::1]:443"] {
            let error = match FixtureConnectProxy::new(vec![address.parse().unwrap()]) {
                Ok(_) => panic!("accepted non-loopback upstream {address}"),
                Err(error) => error,
            };
            assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        }
    }

    fn connect(proxy: &FixtureConnectProxy, destination: SocketAddr) -> TcpStream {
        let mut client = TcpStream::connect(proxy.address).unwrap();
        client.set_read_timeout(Some(BOUND)).unwrap();
        write!(client, "CONNECT {destination} HTTP/1.1\r\n\r\n").unwrap();
        let mut response = [0; 39];
        client.read_exact(&mut response).unwrap();
        assert_eq!(&response, b"HTTP/1.1 200 Connection Established\r\n\r\n");
        client
    }

    #[test]
    fn half_closed_client_receives_full_response() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = listener.local_addr().unwrap();
        let proxy = FixtureConnectProxy::new(vec![destination]).unwrap();
        let worker = thread::spawn(move || {
            let (mut upstream, _) = listener.accept().unwrap();
            upstream.set_read_timeout(Some(BOUND)).unwrap();
            let mut request = Vec::new();
            upstream.read_to_end(&mut request).unwrap();
            assert_eq!(request, b"request");
            upstream.write_all(&vec![42; 65536]).unwrap();
        });
        let mut client = connect(&proxy, destination);
        client.write_all(b"request").unwrap();
        client.shutdown(Shutdown::Write).unwrap();
        let mut response = Vec::new();
        client.read_to_end(&mut response).unwrap();
        assert_eq!(response, vec![42; 65536]);
        worker.join().unwrap();
    }

    #[test]
    fn drop_stops_open_tunnel_and_lifetime_is_configurable() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = listener.local_addr().unwrap();
        assert!(
            FixtureConnectProxy::with_tunnel_lifetime(vec![destination], Duration::ZERO).is_err()
        );
        let proxy =
            FixtureConnectProxy::with_tunnel_lifetime(vec![destination], Duration::from_secs(120))
                .unwrap();
        let mut client = connect(&proxy, destination);
        let (mut upstream, _) = listener.accept().unwrap();
        upstream.set_read_timeout(Some(BOUND)).unwrap();
        let started = Instant::now();
        drop(proxy);
        assert!(started.elapsed() < Duration::from_secs(2));
        assert_eq!(
            read_retry(&mut client, &mut [0], Instant::now() + BOUND).unwrap(),
            0
        );
        assert_eq!(
            read_retry(&mut upstream, &mut [0], Instant::now() + BOUND).unwrap(),
            0
        );

        let proxy = FixtureConnectProxy::with_tunnel_lifetime(
            vec![destination],
            Duration::from_millis(100),
        )
        .unwrap();
        let mut client = connect(&proxy, destination);
        let (_upstream, _) = listener.accept().unwrap();
        assert_eq!(
            read_retry(&mut client, &mut [0], Instant::now() + BOUND).unwrap(),
            0
        );
    }

    #[test]
    fn tunnel_and_reject_unlisted_destination() {
        let upstream = TcpListener::bind("127.0.0.1:0").unwrap();
        let destination = upstream.local_addr().unwrap();
        let proxy = FixtureConnectProxy::new(vec![destination]).unwrap();
        let worker = thread::spawn(move || {
            let (mut stream, _) = upstream.accept().unwrap();
            stream.set_read_timeout(Some(BOUND)).unwrap();
            let mut request = [0; 4];
            stream.read_exact(&mut request).unwrap();
            assert_eq!(&request, b"ping");
            stream.write_all(b"pong").unwrap();
        });
        let mut client = TcpStream::connect(proxy.address).unwrap();
        client.set_read_timeout(Some(BOUND)).unwrap();
        write!(client, "CONNECT {destination} HTTP/1.1\r\n\r\n").unwrap();
        let mut response = [0; 39];
        client.read_exact(&mut response).unwrap();
        assert_eq!(&response, b"HTTP/1.1 200 Connection Established\r\n\r\n");
        client.write_all(b"ping").unwrap();
        let mut reply = [0; 4];
        client.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"pong");
        worker.join().unwrap();
        let mut denied = TcpStream::connect(proxy.address).unwrap();
        denied.set_read_timeout(Some(BOUND)).unwrap();
        denied
            .write_all(b"CONNECT 127.0.0.1:1 HTTP/1.1\r\n\r\n")
            .unwrap();
        let mut response = [0; 26];
        denied.read_exact(&mut response).unwrap();
        assert_eq!(&response, b"HTTP/1.1 403 Forbidden\r\n\r\n");
        assert_eq!(
            proxy.authorities(),
            vec![destination.to_string(), "127.0.0.1:1".to_string()]
        );
    }
}
