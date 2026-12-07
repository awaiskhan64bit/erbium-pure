//! `net`: owned by agent/net.
//!
//! Small synchronous HTTP(S) client. [`fetch`] is the only entry point:
//! it follows a bounded number of redirects, enforces one overall timeout,
//! and caps the response body while it is streamed, never buffering more
//! than `max_bytes + 1`.
//!
//! Built on `ureq` (blocking, pure Rust) with `rustls` for TLS using the
//! `ring` crypto provider.

use std::fmt;
use std::io::Read;
use std::sync::OnceLock;
use std::time::Duration;

use ureq::ResponseExt;

/// Redirects followed before giving up.
pub const MAX_REDIRECTS: u32 = 10;

/// A completed HTTP response.
///
/// Any status code (including 4xx and 5xx) is returned as a `Response`.
/// [`NetError`] is only for transport, protocol and limit failures.
#[derive(Debug)]
pub struct Response {
    /// HTTP status code of the final response.
    pub status: u16,
    /// `Content-Type` header, if present and valid UTF-8.
    pub content_type: Option<String>,
    /// Response body, at most the caller's `max_bytes`.
    pub body: Vec<u8>,
    /// URL after following redirects.
    pub final_url: String,
}

/// Why a fetch failed.
#[derive(Debug)]
pub enum NetError {
    /// The URL could not be parsed, or is not http(s).
    BadUrl(String),
    /// The overall timeout (connect, redirects and body) expired.
    Timeout,
    /// More than [`MAX_REDIRECTS`] redirects were returned.
    TooManyRedirects,
    /// The body exceeded the caller's cap; it was not buffered.
    BodyTooLarge { limit: u64 },
    /// TLS setup or handshake failed.
    Tls(String),
    /// Network or body read failure.
    Io(std::io::Error),
    /// Other HTTP or protocol failure.
    Http(String),
}

impl fmt::Display for NetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NetError::BadUrl(u) => write!(f, "invalid url: {u}"),
            NetError::Timeout => write!(f, "request timed out"),
            NetError::TooManyRedirects => write!(f, "too many redirects"),
            NetError::BodyTooLarge { limit } => {
                write!(f, "response body exceeds {limit} bytes")
            }
            NetError::Tls(m) => write!(f, "tls: {m}"),
            NetError::Io(e) => write!(f, "io: {e}"),
            NetError::Http(m) => write!(f, "http: {m}"),
        }
    }
}

impl std::error::Error for NetError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            NetError::Io(e) => Some(e),
            _ => None,
        }
    }
}

impl From<std::io::Error> for NetError {
    fn from(e: std::io::Error) -> Self {
        match e.kind() {
            std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock => NetError::Timeout,
            // Body reads wrap ureq errors in an io::Error; unwrap those first.
            _ if e.get_ref().is_some_and(|inner| inner.is::<ureq::Error>()) => {
                NetError::from(ureq::Error::from(e))
            }
            _ => NetError::Io(e),
        }
    }
}

impl From<ureq::Error> for NetError {
    fn from(e: ureq::Error) -> Self {
        match e {
            ureq::Error::BadUri(u) => NetError::BadUrl(u),
            ureq::Error::Timeout(_) => NetError::Timeout,
            ureq::Error::TooManyRedirects => NetError::TooManyRedirects,
            ureq::Error::BodyExceedsLimit(limit) => NetError::BodyTooLarge { limit },
            ureq::Error::Tls(m) => NetError::Tls(m.to_string()),
            ureq::Error::Io(e) => NetError::from(e),
            other => NetError::Http(other.to_string()),
        }
    }
}

/// Fetch `url`, following up to [`MAX_REDIRECTS`] redirects.
///
/// `timeout` bounds the whole operation, including redirects and reading the
/// body. The body is read in a streaming fashion and at most `max_bytes` are
/// kept; a longer body yields [`NetError::BodyTooLarge`].
pub fn fetch(url: &str, timeout: Duration, max_bytes: usize) -> Result<Response, NetError> {
    ensure_crypto_provider();

    let uri: ureq::http::Uri = url
        .parse()
        .map_err(|e| NetError::BadUrl(format!("{url}: {e}")))?;
    if !matches!(uri.scheme_str(), Some("http") | Some("https")) || uri.authority().is_none() {
        return Err(NetError::BadUrl(format!("not an http(s) url: {url}")));
    }

    let agent: ureq::Agent = ureq::Agent::config_builder()
        .timeout_global(Some(timeout))
        .max_redirects(MAX_REDIRECTS)
        // A browser wants the 404 page too, not an error.
        .http_status_as_error(false)
        .build()
        .into();

    let mut res = agent.get(uri).call()?;
    let status = res.status().as_u16();
    let content_type = res
        .headers()
        .get(ureq::http::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let final_url = res.get_uri().to_string();

    let limit = max_bytes as u64;
    let mut body = Vec::new();
    // take(limit + 1) distinguishes "exactly at the cap" from "over it"
    // without ever buffering more than one byte past the cap.
    res.body_mut()
        .as_reader()
        .take(limit.saturating_add(1))
        .read_to_end(&mut body)?;
    if body.len() as u64 > limit {
        return Err(NetError::BodyTooLarge { limit });
    }

    Ok(Response {
        status,
        content_type,
        body,
        final_url,
    })
}

/// rustls needs a process-wide crypto provider. ureq is built without its
/// default `aws-lc-rs`, so install `ring` once; ignore if one is already set.
fn ensure_crypto_provider() {
    static INSTALL: OnceLock<()> = OnceLock::new();
    INSTALL.get_or_init(|| {
        // Deprecated only because ring lacks post-quantum key exchange;
        // it is still the pure-Rust, no-CMake provider we want here.
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
    });
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;
    use std::thread::{self, JoinHandle};
    use std::time::{Duration, Instant};

    use super::*;

    /// Loopback HTTP server for tests. Never touches the network.
    struct TestServer {
        addr: SocketAddr,
        stop: Arc<AtomicBool>,
        thread: Option<JoinHandle<()>>,
    }

    impl TestServer {
        fn start(handler: impl Fn(&str) -> Vec<u8> + Send + 'static) -> Self {
            let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind loopback");
            listener.set_nonblocking(true).expect("nonblocking");
            let addr = listener.local_addr().expect("local addr");
            let stop = Arc::new(AtomicBool::new(false));
            let stop_thread = Arc::clone(&stop);
            let thread = thread::spawn(move || {
                while !stop_thread.load(Ordering::Relaxed) {
                    let (mut sock, _) = match listener.accept() {
                        Ok(pair) => pair,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(2));
                            continue;
                        }
                        Err(_) => break,
                    };
                    // Accepted sockets inherit the listener's non-blocking mode
                    // on Windows; the request read must block.
                    sock.set_nonblocking(false).expect("blocking socket");
                    // A wedged test client must not hang the suite in Drop.
                    sock.set_read_timeout(Some(Duration::from_secs(5)))
                        .expect("read timeout");
                    sock.set_write_timeout(Some(Duration::from_secs(5)))
                        .expect("write timeout");
                    let path = read_request_path(&mut sock);
                    let response = handler(&path);
                    let _ = sock.write_all(&response);
                    // Half-close and drain so the client sees a clean EOF
                    // instead of a reset on Windows.
                    let _ = sock.shutdown(Shutdown::Write);
                    let mut drain = [0u8; 512];
                    while let Ok(n) = sock.read(&mut drain) {
                        if n == 0 {
                            break;
                        }
                    }
                }
            });
            Self {
                addr,
                stop,
                thread: Some(thread),
            }
        }

        fn url(&self, path: &str) -> String {
            format!("http://{}{}", self.addr, path)
        }
    }

    impl Drop for TestServer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Relaxed);
            if let Some(t) = self.thread.take() {
                let _ = t.join();
            }
        }
    }

    fn read_request_path(sock: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let mut chunk = [0u8; 1024];
        while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 64 * 1024 {
            match sock.read(&mut chunk) {
                Ok(0) | Err(_) => break,
                Ok(n) => buf.extend_from_slice(&chunk[..n]),
            }
        }
        String::from_utf8_lossy(&buf)
            .lines()
            .next()
            .unwrap_or("")
            .split_whitespace()
            .nth(1)
            .unwrap_or("/")
            .to_string()
    }

    fn response(status: &str, headers: &[(&str, &str)], body: &[u8]) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {status}\r\nConnection: close\r\n");
        for (k, v) in headers {
            out.push_str(&format!("{k}: {v}\r\n"));
        }
        out.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
        let mut out = out.into_bytes();
        out.extend_from_slice(body);
        out
    }

    fn redirect(location: &str) -> Vec<u8> {
        response("302 Found", &[("Location", location)], b"")
    }

    #[test]
    fn fetches_200_with_metadata() {
        let server = TestServer::start(|_| {
            response("200 OK", &[("Content-Type", "text/html; charset=utf-8")], b"<p>hi</p>")
        });

        let res = fetch(&server.url("/page"), Duration::from_secs(5), 4096).expect("fetch");

        assert_eq!(res.status, 200);
        assert_eq!(res.content_type.as_deref(), Some("text/html; charset=utf-8"));
        assert_eq!(res.body, b"<p>hi</p>");
        assert_eq!(res.final_url, server.url("/page"));
    }

    #[test]
    fn returns_error_status_as_response() {
        let server = TestServer::start(|_| response("404 Not Found", &[], b"missing"));

        let res = fetch(&server.url("/nope"), Duration::from_secs(5), 4096).expect("fetch");

        assert_eq!(res.status, 404);
        assert_eq!(res.body, b"missing");
    }

    #[test]
    fn follows_redirects_and_reports_final_url() {
        let server = TestServer::start(|path| match path {
            "/start" => redirect("/final"),
            "/final" => response("200 OK", &[], b"done"),
            _ => response("500 Internal Server Error", &[], b"?"),
        });

        let res = fetch(&server.url("/start"), Duration::from_secs(5), 4096).expect("fetch");

        assert_eq!(res.status, 200);
        assert_eq!(res.body, b"done");
        assert_eq!(res.final_url, server.url("/final"));
    }

    #[test]
    fn stops_redirect_loops() {
        let server = TestServer::start(|_| redirect("/loop"));

        let err = fetch(&server.url("/loop"), Duration::from_secs(5), 4096).unwrap_err();

        assert!(matches!(err, NetError::TooManyRedirects), "got {err:?}");
    }

    #[test]
    fn reads_chunked_body() {
        let server = TestServer::start(|_| {
            b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n\
              5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"
                .to_vec()
        });

        let res = fetch(&server.url("/chunked"), Duration::from_secs(5), 4096).expect("fetch");

        assert_eq!(res.status, 200);
        assert_eq!(res.body, b"hello world");
    }

    #[test]
    fn enforces_body_cap() {
        let big = vec![b'x'; 16 * 1024];
        let server = TestServer::start(move |_| response("200 OK", &[], &big));

        let err = fetch(&server.url("/big"), Duration::from_secs(5), 1024).unwrap_err();

        assert!(
            matches!(err, NetError::BodyTooLarge { limit: 1024 }),
            "got {err:?}"
        );
    }

    #[test]
    fn allows_body_exactly_at_cap() {
        let body = vec![b'y'; 1024];
        let server = TestServer::start(move |_| response("200 OK", &[], &body));

        let res = fetch(&server.url("/exact"), Duration::from_secs(5), 1024).expect("fetch");

        assert_eq!(res.body.len(), 1024);
    }

    #[test]
    fn times_out_on_slow_server() {
        let server = TestServer::start(|_| {
            thread::sleep(Duration::from_millis(600));
            response("200 OK", &[], b"late")
        });

        let started = Instant::now();
        let err = fetch(&server.url("/slow"), Duration::from_millis(100), 4096).unwrap_err();
        let elapsed = started.elapsed();

        assert!(matches!(err, NetError::Timeout), "got {err:?}");
        assert!(elapsed < Duration::from_millis(500), "took {elapsed:?}");
    }

    #[test]
    fn rejects_bad_urls_without_connecting() {
        for url in ["not a url", "file:///etc/passwd", "ftp://example.com/x"] {
            let err = fetch(url, Duration::from_secs(1), 1024).unwrap_err();
            assert!(matches!(err, NetError::BadUrl(_)), "{url} gave {err:?}");
        }
    }
}
