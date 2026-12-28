//! Minimal HTTP/1.1 for the eSCL endpoints.
//!
//! Deliberately synchronous and thread-per-connection: the scan pipeline blocks
//! on `sane_read`, so an async runtime would only add a blocking bridge. What
//! this must get right is the framing eSCL clients rely on — `Content-Length`
//! for documents, chunked transfer for pages, and `Connection: keep-alive` so a
//! phone does not reconnect for every NextDocument poll.

use std::any::Any;
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{IpAddr, TcpStream};
use std::panic::{self, AssertUnwindSafe};
use std::time::Duration;

pub const MIME_PDF: &str = "application/pdf";
pub const MIME_JPEG: &str = "image/jpeg";
pub const MIME_PNG: &str = "image/png";
pub const MIME_TIFF: &str = "image/tiff";
pub const MIME_XML: &str = "text/xml";
pub const MIME_HTML: &str = "text/html";

const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_BODY_BYTES: usize = 512 * 1024;
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Method {
    Get,
    Post,
    Put,
    Delete,
    Head,
    Options,
}

impl Method {
    fn parse(text: &str) -> Option<Method> {
        Some(match text {
            "GET" => Method::Get,
            "POST" => Method::Post,
            "PUT" => Method::Put,
            "DELETE" => Method::Delete,
            "HEAD" => Method::Head,
            "OPTIONS" => Method::Options,
            _ => return None,
        })
    }

    fn name(&self) -> &'static str {
        match self {
            Method::Get => "GET",
            Method::Post => "POST",
            Method::Put => "PUT",
            Method::Delete => "DELETE",
            Method::Head => "HEAD",
            Method::Options => "OPTIONS",
        }
    }
}

pub struct Request {
    pub method: Method,
    /// The request target, percent-decoding left to the router.
    pub uri: String,
    /// What the request line said after the URI, as `major.minor`. It is kept because
    /// it decides the reply: a 1.0 client cannot read a chunked body, and it has no
    /// keep-alive to assume, so answering it in 1.1 form is a page it cannot use.
    pub version: (u8, u8),
    pub(crate) headers: Vec<(String, String)>,
    pub body: Vec<u8>,
    /// The address the socket was speaking to, for the routes that record what a person
    /// did to the spool. `None` is a request that came from nowhere — a caller driving the
    /// server in-process (`Request::new`), which is every test and no client.
    pub peer: Option<IpAddr>,
}

impl Request {
    /// A request that arrives from somewhere other than a socket.
    ///
    /// The endpoints answer on method and URI alone, so a caller driving the
    /// server directly has no headers to give it. `headers` stays crate-private:
    /// a socket is the only thing that gets to say what a client sent.
    pub fn new(method: Method, uri: impl Into<String>, body: Vec<u8>) -> Request {
        Request {
            method,
            uri: uri.into(),
            version: (1, 1),
            headers: Vec::new(),
            body,
            peer: None,
        }
    }

    /// The line this request came in on, the way the error page repeats it.
    fn request_line(&self) -> String {
        let version = if self.version == (0, 9) {
            String::new()
        } else {
            format!(" HTTP/{}.{}", self.version.0, self.version.1)
        };
        format!("{} {}{}", self.method.name(), self.uri, version)
    }

    /// What upstream's error page repeats: the line, then every header, each on its own
    /// line. A person reads this page when a device refused to be added, and the headers
    /// are the half that says which client asked for what.
    fn echoed(&self) -> String {
        let mut lines = Vec::with_capacity(self.headers.len() + 1);
        lines.push(self.request_line());
        lines.extend(self.headers.iter().map(|(k, v)| format!("{k}: {v}")));
        lines.join("\n")
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| k == &name)
            .map(|(_, v)| v.as_str())
    }

    /// Whether this connection may carry a second request, and a body more than one
    /// framing. HTTP/1.0 says no unless the client asks; 1.1 says yes unless it objects.
    fn can_keep_alive(&self) -> bool {
        if self.version >= (1, 1) {
            !self.wants_close()
        } else {
            self.header("connection")
                .is_some_and(|c| c.to_ascii_lowercase().contains("keep-alive"))
        }
    }

    /// macOS requests an automatic document format; iOS's Notes app and the
    /// AirPrint stack announce themselves, and upstream turns off format
    /// selection for those because they misparse what they ask for.
    pub fn is_airscan(&self) -> bool {
        self.header("user-agent")
            .is_some_and(|ua| ua.to_ascii_lowercase().contains("airscan"))
    }

    pub fn wants_close(&self) -> bool {
        self.header("connection")
            .is_some_and(|c| c.to_ascii_lowercase().contains("close"))
    }
}

/// A response body: a fixed buffer, or a closure that streams into the chunked
/// writer. The closure form is what lets a scan be pushed out page by page.
pub enum Body {
    Empty,
    Bytes(Vec<u8>),
    Stream(Box<dyn FnOnce(&mut dyn Write) -> io::Result<()> + Send>),
}

pub struct Response {
    pub status: u16,
    pub content_type: Option<String>,
    pub location: Option<String>,
    pub extra: Vec<(String, String)>,
    body: Body,
}

impl Response {
    pub fn ok(content_type: &str, bytes: impl Into<Vec<u8>>) -> Response {
        Response {
            status: 200,
            content_type: Some(content_type.to_string()),
            location: None,
            extra: Vec::new(),
            body: Body::Bytes(bytes.into()),
        }
    }

    pub fn xml(text: impl Into<String>) -> Response {
        Response::ok(MIME_XML, text.into().into_bytes())
    }

    /// The page says what a device can do right now, and its stylesheet is compiled
    /// in — a copy from the browser's cache is an older daemon's answer.
    pub fn html(text: impl Into<String>) -> Response {
        Response::ok(MIME_HTML, text.into().into_bytes())
            .with_header("Cache-Control", "no-store")
    }

    /// eSCL clients treat these three as "scanner busy, ask again", not as an
    /// error, so they must not carry a body.
    pub fn status_only(status: u16) -> Response {
        Response {
            status,
            content_type: None,
            location: None,
            extra: Vec::new(),
            body: Body::Empty,
        }
    }

    /// A request nothing answered. Upstream answers this one with a page rather than a
    /// bare code, because the reader is a person: a wrong URL in a browser, or the
    /// answer a phone got when the scanner could not be added. The eSCL refusals stay
    /// status-only, since those go to a client that parses the code and discards a body.
    pub fn not_found(request: &Request) -> Response {
        let mut response = Response::html(error_page(404, &request.echoed()));
        response.status = 404;
        response
    }

    pub fn stream(status: u16, content_type: &str, f: impl FnOnce(&mut dyn Write) -> io::Result<()> + Send + 'static) -> Response {
        Response {
            status,
            content_type: Some(content_type.to_string()),
            location: None,
            extra: Vec::new(),
            body: Body::Stream(Box::new(f)),
        }
    }

    pub fn with_header(mut self, name: &str, value: impl Into<String>) -> Response {
        self.extra.push((name.to_ascii_lowercase(), value.into()));
        self
    }

    pub fn created(location: &str) -> Response {
        let mut resp = Response::status_only(201);
        resp.location = Some(location.to_string());
        resp
    }

    /// The whole body in one piece, running the stream if that is what it is.
    ///
    /// A response being served goes to a socket as it is produced; this is for the
    /// caller that has no socket, which today means a test that wants to say a page
    /// came back as the format it was asked for.
    pub fn drain(&mut self) -> io::Result<Vec<u8>> {
        match std::mem::replace(&mut self.body, Body::Empty) {
            Body::Empty => Ok(Vec::new()),
            Body::Bytes(bytes) => Ok(bytes),
            Body::Stream(write) => {
                let mut out = Vec::new();
                write(&mut out)?;
                Ok(out)
            }
        }
    }

    /// Run the body into a writer the daemon chose rather than one a client is
    /// reading: the spool, which needs the same page a socket would get, at the same
    /// cost in memory (one chunk).
    ///
    /// An error here is the writer's, and the job treats it as a client that hung up —
    /// a full disk releases the scanner rather than wedging the process holding it.
    pub fn write_to(&mut self, w: &mut dyn Write) -> io::Result<()> {
        match std::mem::replace(&mut self.body, Body::Empty) {
            Body::Empty => Ok(()),
            Body::Bytes(bytes) => w.write_all(&bytes),
            Body::Stream(write) => write(w),
        }
    }
}

const REASON: &[(u16, &str)] = &[
    (200, "OK"),
    (201, "Created"),
    (302, "Found"),
    (400, "Bad Request"),
    (403, "Forbidden"),
    (404, "Not Found"),
    (405, "Method Not Allowed"),
    (409, "Conflict"),
    (413, "Payload Too Large"),
    (500, "Internal Server Error"),
    (503, "Service Unavailable"),
];

/// What upstream's `ErrorPage` says: the code, then the line that could not be
/// placed. That text is the client's and the page is read by a browser, so every line
/// goes in escaped — the same five characters the eSCL documents escape.
fn error_page(status: u16, line: &str) -> String {
    let title = format!("Error {status}: {}", reason(status));
    let echoed = line
        .lines()
        .map(|l| format!("{}<br>", crate::xml::escape(l)))
        .collect::<Vec<_>>()
        .join("\n");
    format!(
        "<!DOCTYPE HTML>\n<html>\n<head>\n<meta charset='utf-8'/>\n<title>{title}</title>\n<style>body {{ font-family:sans-serif }}\n</style>\n</head>\n<body>\n<h1>{title}</h1>\n<p>when processing request: </p>\n\n<p>{echoed}\n</p>\n</body>\n</html>\n"
    )
}

fn reason(status: u16) -> &'static str {
    REASON
        .iter()
        .find(|(code, _)| *code == status)
        .map(|(_, text)| *text)
        .unwrap_or("Unknown")
}

/// The address a client came from, in the form a person recognises: a dual-stack listener
/// reports an IPv4 client as `::ffff:192.168.1.36`, which is one address written twice. The
/// gate undoes the same mapping before its rules (`access.rs:77`), so this decides only how a
/// line reads, never who is answered.
pub(crate) fn client_addr(peer: IpAddr) -> IpAddr {
    match peer {
        IpAddr::V6(v6) => v6.to_ipv4_mapped().map_or(peer, IpAddr::V4),
        other => other,
    }
}

/// One keep-alive connection. Owns both halves of the socket so a long chunked
/// body cannot starve the reader.
pub struct Conn {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    peer: Option<IpAddr>,
}

impl Conn {
    pub fn new(stream: TcpStream) -> io::Result<Conn> {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(IDLE_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IDLE_TIMEOUT));
        let peer = stream.peer_addr().ok().map(|a| client_addr(a.ip()));
        Ok(Conn {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
            peer,
        })
    }

    /// `None` means the peer closed the connection between requests.
    pub fn request(&mut self) -> io::Result<Option<Request>> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let mut parts = line.trim_end().split_whitespace();
        let (Some(method), Some(uri)) = (parts.next(), parts.next()) else {
            // A line that is not a request. Upstream marks the request invalid and
            // renders its error page for 400 (`httpserver.cpp:416`); saying nothing and
            // hanging up leaves a scanner app with a connection error and nothing to show
            // the person who asked why.
            self.write_page(400, &line)?;
            return Ok(None);
        };
        let Some(method) = Method::parse(method) else {
            // Upstream parses any verb at all and lets the router decide, and every
            // route it has asks for its own verb (`server.cpp:596-655`) — so a verb it
            // does not use is a path it did not recognise, which is 404. Not 405: that
            // would claim the endpoint exists and only the verb is wrong.
            self.write_page(404, &line)?;
            return Ok(None);
        };
        // `HTTP/1.1`, or whatever a homebrew client typed. A request line without it is
        // 0.9 and gets the oldest answer, which is the one it can read.
        let version = parts
            .next()
            .and_then(|v| v.strip_prefix("HTTP/"))
            .and_then(|v| {
                let (major, minor) = v.split_once('.')?;
                Some((major.parse().ok()?, minor.parse().ok()?))
            })
            .unwrap_or((0, 9));
        let uri = uri.to_string();

        let mut headers = Vec::new();
        let mut read = line.len();
        loop {
            let mut field = String::new();
            let n = self.reader.read_line(&mut field)?;
            read += n;
            if n == 0 || field == "\r\n" || field == "\n" {
                break;
            }
            if read > MAX_HEADER_BYTES {
                return Err(io::Error::new(io::ErrorKind::InvalidInput, "header too large"));
            }
            let Some((name, value)) = field.split_once(':') else {
                continue;
            };
            headers.push((
                name.trim().to_ascii_lowercase(),
                value.trim().to_string(),
            ));
        }

        let length: usize = headers
            .iter()
            .find(|(k, _)| k == "content-length")
            .and_then(|(_, v)| v.trim().parse().ok())
            .unwrap_or(0);
        if length > MAX_BODY_BYTES {
            self.write_page(413, &line)?;
            return Ok(None);
        }
        // Chunked request bodies do not appear in eSCL; a missing length on a
        // POST means the client sent nothing worthwhile.
        let mut body = vec![0u8; length];
        if length > 0 {
            self.reader.read_exact(&mut body)?;
        }
        Ok(Some(Request {
            method,
            uri,
            version,
            headers,
            body,
            peer: self.peer,
        }))
    }

    pub fn respond(&mut self, request: &Request, response: Response) -> io::Result<bool> {
        let keep_alive = request.can_keep_alive();
        // The version of the request, not of this server: a client that spoke 1.0 and is
        // answered in 1.1 has been told its own framing rules do not apply to it. A line
        // with no version is 0.9, which has no status line at all, so the oldest one that
        // can be written is the answer.
        let answering = request.version.max((1, 0));
        let head = format!(
            "HTTP/{}.{} {} {}\r\nServer: AirSane\r\nConnection: {}\r\n",
            answering.0,
            answering.1,
            response.status,
            reason(response.status),
            if keep_alive { "keep-alive" } else { "close" }
        );
        let mut head = head;
        if let Some(ct) = &response.content_type {
            head.push_str(&format!("Content-Type: {ct}\r\n"));
        }
        if let Some(loc) = &response.location {
            head.push_str(&format!("Location: {loc}\r\n"));
        }
        for (name, value) in &response.extra {
            head.push_str(&format!("{}: {}\r\n", title_case(name), value));
        }

        match response.body {
            Body::Empty => {
                head.push_str("Content-Length: 0\r\n");
                head.push_str("\r\n");
                self.writer.write_all(head.as_bytes())?;
            }
            Body::Bytes(bytes) => {
                head.push_str(&format!("Content-Length: {}\r\n\r\n", bytes.len()));
                self.writer.write_all(head.as_bytes())?;
                if request.method != Method::Head {
                    self.writer.write_all(&bytes)?;
                }
            }
            Body::Stream(write) if keep_alive => {
                head.push_str("Transfer-Encoding: chunked\r\n\r\n");
                self.writer.write_all(head.as_bytes())?;
                if request.method == Method::Head {
                    self.writer.write_all(b"0\r\n\r\n")?;
                } else {
                    let mut chunked = Chunked::new(&mut self.writer);
                    let out = body_result(|| write(&mut chunked));
                    // The terminator goes out either way. A page that stopped because the
                    // encoder died is still a finished message, and the difference between a
                    // finished message and a torn socket is the difference between a client
                    // that reads a short scan and a client that retries once a second — which
                    // is how one bad page on 2026-12-27 22:54 became 92 `SANE error 9` and a
                    // child per second until the device was wedged.
                    chunked.finish()?;
                    out?;
                }
            }
            // A body of unknown length to a client that cannot take chunks: the bytes go
            // out raw and the closing of the socket is what says the page ended. Which is
            // why the answer is `false` — this connection is finished with.
            Body::Stream(write) => {
                head.push_str("\r\n");
                self.writer.write_all(head.as_bytes())?;
                if request.method != Method::Head {
                    body_result(|| write(&mut self.writer))?;
                }
            }
        }
        self.writer.flush()?;
        Ok(keep_alive)
    }

    /// The three answers that happen before a request exists: a line that is not one, a
    /// verb no route takes, and a body too large to have been offered. Upstream gives its
    /// error page for the first two (`httpserver.cpp:416-423`), so these do too. The
    /// status line says 1.1 whatever was asked — the version only matters where the
    /// framing does, and this is a length, a body, and a closed socket.
    fn write_page(&mut self, status: u16, line: &str) -> io::Result<()> {
        let page = error_page(status, line.trim_end());
        self.writer.write_all(
            format!(
                "HTTP/1.1 {status} {}\r\nContent-Type: {MIME_HTML}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                reason(status),
                page.len()
            )
            .as_bytes(),
        )?;
        self.writer.write_all(page.as_bytes())?;
        self.writer.flush()
    }
}

fn title_case(name: &str) -> String {
    name.split('-')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(c) => c.to_uppercase().collect::<String>() + chars.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join("-")
}

/// Chunked transfer framing that presents itself as a plain writer, so the scan
/// pipeline can `write_all` image rows without knowing about HTTP.
struct Chunked<'a, W: Write> {
    inner: &'a mut W,
    open: bool,
}

impl<'a, W: Write> Chunked<'a, W> {
    fn new(inner: &'a mut W) -> Chunked<'a, W> {
        Chunked { inner, open: true }
    }

    fn finish(&mut self) -> io::Result<()> {
        if self.open {
            self.open = false;
            self.inner.write_all(b"0\r\n\r\n")?;
        }
        Ok(())
    }
}

impl<W: Write> Write for Chunked<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if !self.open {
            return Err(io::Error::new(io::ErrorKind::WriteZero, "chunked body finished"));
        }
        // Keep each chunk to a page-ish size; a 40 KB line from sane_read is
        // fine, but a whole JPEG must not become one enormous chunk.
        let take = buf.len().min(64 * 1024);
        self.inner
            .write_all(format!("{:X}\r\n", take).as_bytes())?;
        self.inner.write_all(&buf[..take])?;
        self.inner.write_all(b"\r\n")?;
        Ok(take)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

/// Run a response body, turning a panic inside it into an error the connection can report.
///
/// Every panic found in a body so far was the row pipeline's arithmetic — `filters.rs:416`
/// indexed an 850-pixel RGB row with a grey divisor — which is a thing that can happen to one
/// page and not to the next one off the same glass. Letting it unwind took the thread down with
/// it, and the thread was the only thing that knew the page had failed: no line in the journal,
/// and the scanner left half-open behind it. `AssertUnwindSafe` is honest here because the state
/// a body touches is either dropped by the unwind — the job's `Finished` guard runs on the way
/// out and cancels the child — or a mutex this daemon already takes out of poison by hand.
fn body_result(write: impl FnOnce() -> io::Result<()>) -> io::Result<()> {
    match panic::catch_unwind(AssertUnwindSafe(write)) {
        Ok(out) => out,
        Err(payload) => Err(io::Error::other(format!(
            "the response body panicked: {}",
            // `*`, not `&payload`: a `Box` is `'static`, so `&payload` satisfies the
            // `&(dyn Any + Send)` parameter by describing the box itself and every downcast
            // below misses. That is how a real index-out-of-bounds came out as "a panic that
            // carried no message" the first time this ran.
            panic_text(&*payload)
        ))),
    }
}

/// What a panicked with, as one line: that text is what a person reads in the journal, and the
/// payload is the only place it exists.
fn panic_text(payload: &(dyn Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "a panic that carried no message".to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};

    /// Drive `Conn` over a real loopback pair: `f` is the server side, the
    /// returned vector is every byte the client saw.
    fn exchange<T: Send + 'static>(raw: &str, f: impl FnOnce(&mut Conn) -> io::Result<T> + Send + 'static) -> (T, Vec<u8>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (stream, _) = listener.accept().unwrap();
            let mut conn = Conn::new(stream).unwrap();
            f(&mut conn).unwrap()
        });
        let mut client = TcpStream::connect(addr).unwrap();
        client.write_all(raw.as_bytes()).unwrap();
        let _ = client.shutdown(std::net::Shutdown::Write);
        let mut out = Vec::new();
        client.read_to_end(&mut out).unwrap();
        drop(client);
        (server.join().unwrap(), out)
    }

    const GET_CAPS: &str = "GET /eSCL/ScannerCapabilities HTTP/1.1\r\nHost: printer\r\nUser-Agent: airscan-eSCL/0.99\r\n\r\n";

    #[test]
    fn a_get_is_parsed_without_a_body() {
        let (req, _) = exchange(GET_CAPS, |conn| conn.request());
        let req = req.expect("request");
        assert_eq!(req.method, Method::Get);
        assert_eq!(req.uri, "/eSCL/ScannerCapabilities");
        assert_eq!(req.version, (1, 1));
        assert!(req.body.is_empty());
        assert_eq!(req.header("host"), Some("printer"));
        assert!(req.is_airscan());
        // The address came with it, because that is what a spool action is credited to.
        assert_eq!(req.peer.map(|peer| peer.to_string()).as_deref(), Some("127.0.0.1"));
    }

    /// A dual-stack listener says `::ffff:192.168.1.36` for a client whose address is
    /// `192.168.1.36`. The audit line of `#88` and the gate's refusal both name a client, and
    /// neither should have to say it twice.
    #[test]
    fn an_ipv4_client_on_a_v6_socket_is_named_by_its_v4_address() {
        let mapped: IpAddr = "::ffff:192.168.1.36".parse().unwrap();
        assert_eq!(client_addr(mapped).to_string(), "192.168.1.36");
        let v6: IpAddr = "fd00:26::5".parse().unwrap();
        assert_eq!(client_addr(v6), v6);
        let v4: IpAddr = "192.168.1.36".parse().unwrap();
        assert_eq!(client_addr(v4), v4);
    }

    #[test]
    fn a_post_body_is_read_up_to_content_length() {
        let raw = "POST /eSCL/ScanJobs HTTP/1.1\r\nContent-Length: 11\r\nContent-Type: text/xml\r\n\r\n<?xml?><x/>";
        let (req, _) = exchange(raw, |conn| conn.request());
        let req = req.expect("request");
        assert_eq!(req.method, Method::Post);
        assert_eq!(req.body, b"<?xml?><x/>");
    }

    /// Upstream keeps no verb table: an unknown method reaches no route and is answered
    /// 404. A 405 asserts that the path is real and only the verb is wrong, which is a
    /// fact about this server that no eSCL client ever asked for.
    #[test]
    fn an_unknown_method_is_answered_as_absent() {
        let (req, out) = exchange("TRACE / HTTP/1.1\r\n\r\n", |conn| conn.request());
        assert!(req.is_none());
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("HTTP/1.1 404 "), "{text}");
        assert!(text.contains("Error 404: Not Found"), "{text}");
        assert!(text.contains("<p>TRACE / HTTP/1.1<br>"), "{text}");
        assert!(text.contains("Connection: close\r\n"), "{text}");
    }

    /// What the page is for: the line the client actually sent, repeated back. It is the
    /// client's text going into a browser, so it goes in escaped — upstream's page does
    /// the same through `WebPage::addText`.
    #[test]
    fn the_error_page_repeats_the_line_without_letting_it_be_markup() {
        let (req, out) = exchange(
            "FROB /<img src=x onerror=alert(1)> HTTP/1.1\r\n\r\n",
            |conn| conn.request(),
        );
        assert!(req.is_none());
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("&lt;img src=x onerror=alert(1)&gt;"), "{text}");
        assert!(!text.contains("<img"), "{text}");
    }

    /// The routed 404 is the answer a phone gets when the scanner will not add, and
    /// upstream hands back the whole exchange rather than only its first line: the
    /// headers are what say which client asked, which is the half worth pasting.
    #[test]
    fn an_absent_path_hands_back_every_header() {
        let mut request = Request::new(Method::Options, "/eSCL/ScannerCapabilities", Vec::new());
        request.headers.push(("host".into(), "box.local".into()));
        request
            .headers
            .push(("user-agent".into(), "Escl Scan Client".into()));
        let response = Response::not_found(&request);
        let Body::Bytes(page) = &response.body else {
            panic!("the page is a buffer, not a stream");
        };
        let page = String::from_utf8_lossy(page);
        for line in [
            "OPTIONS /eSCL/ScannerCapabilities HTTP/1.1",
            "host: box.local",
            "user-agent: Escl Scan Client",
        ] {
            assert!(page.contains(&format!("{line}<br>")), "{line}: {page}");
        }
    }

    /// A request line that is not a request — a port probe, a client that opened the
    /// socket and changed its mind — used to be a silent hang-up, which reaches a person
    /// as "scanner unavailable" with nothing to read. Upstream marks the request invalid
    /// and renders its page for 400.
    #[test]
    fn a_line_that_is_not_a_request_is_still_answered() {
        let (req, out) = exchange("\r\n", |conn| conn.request());
        assert!(req.is_none());
        let text = String::from_utf8_lossy(&out);
        assert!(text.starts_with("HTTP/1.1 400 "), "{text}");
        assert!(text.contains("Error 400: Bad Request"), "{text}");
    }

    /// A 1.0 client is answered in 1.0, closed, and with the body raw: it has no chunked
    /// framing to read, and a page it cannot end is a page it cannot save.
    #[test]
    fn an_http_1_0_client_is_never_given_chunks() {
        let (keep_alive, out) = exchange("GET /eSCL/ScannerIcon HTTP/1.0\r\n\r\n", |conn| {
            let req = conn.request()?.unwrap();
            assert_eq!(req.version, (1, 0));
            conn.respond(&req, Response::stream(200, "image/jpeg", |w| w.write_all(b"abcd")))
        });
        let text = String::from_utf8_lossy(&out);
        assert!(!keep_alive, "1.0 is not persistent unless the client says so");
        assert!(text.starts_with("HTTP/1.0 200 OK\r\n"), "{text}");
        assert!(text.contains("Connection: close\r\n"), "{text}");
        assert!(!text.contains("Transfer-Encoding"), "{text}");
        assert!(text.ends_with("abcd"), "{text}");
    }

    /// `Connection: Keep-Alive` on a 1.0 request is what it sounds like, and a client
    /// that sent it can read the framing that comes with it.
    #[test]
    fn an_http_1_0_client_can_ask_to_stay() {
        let (keep_alive, out) = exchange(
            "GET /eSCL/ScannerIcon HTTP/1.0\r\nConnection: Keep-Alive\r\n\r\n",
            |conn| {
                let req = conn.request()?.unwrap();
                conn.respond(&req, Response::stream(200, "image/jpeg", |w| w.write_all(b"ab")))
            },
        );
        let text = String::from_utf8_lossy(&out);
        assert!(keep_alive, "{text}");
        assert!(text.contains("Transfer-Encoding: chunked"), "{text}");
    }

    /// A request line without a version is HTTP/0.9: no headers of any kind, so the
    /// answer cannot carry any that the client would parse.
    #[test]
    fn a_request_line_without_a_version_is_the_oldest_one() {
        let (keep_alive, out) = exchange("GET /eSCL\r\n\r\n", |conn| {
            let req = conn.request()?.unwrap();
            assert_eq!(req.version, (0, 9));
            conn.respond(&req, Response::xml("<scan:x/>"))
        });
        let text = String::from_utf8_lossy(&out);
        assert!(!keep_alive, "0.9 has no persistence to assume");
        // Written as the oldest version that has a status line, because 0.9 has none:
        // the framing is 0.9's — no chunks, the close ends the body — but the head the
        // client reads has to be a head.
        assert!(text.starts_with("HTTP/1.0 200 OK\r\n"), "{text}");
    }

    #[test]
    fn a_oversized_body_is_refused_before_it_is_read() {
        let raw = format!("POST /eSCL/ScanJobs HTTP/1.1\r\nContent-Length: {}\r\n\r\n", MAX_BODY_BYTES + 1);
        let (req, out) = exchange(&raw, |conn| conn.request());
        assert!(req.is_none());
        assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 413 "));
    }

    #[test]
    fn a_buffered_response_carries_content_length_and_survives_keep_alive() {
        let (keep_alive, out) = exchange(GET_CAPS, |conn| {
            let req = conn.request()?.unwrap();
            conn.respond(&req, Response::xml("<scan:x/>"))
        });
        let head = String::from_utf8_lossy(&out);
        assert!(keep_alive, "eSCL clients poll NextDocument on one connection");
        assert!(head.contains("HTTP/1.1 200 OK\r\n"), "{head}");
        assert!(head.contains("Content-Type: text/xml\r\n"), "{head}");
        assert!(head.contains("Content-Length: 9\r\n"), "{head}");
        assert!(out.ends_with(b"<scan:x/>"));
    }

    /// A page is the daemon's answer about a device as it stands now, and the skin is
    /// compiled in, so a browser copy is an old daemon's page.
    #[test]
    fn a_page_is_not_cacheable() {
        let (_, out) = exchange(GET_CAPS, |conn| {
            let req = conn.request()?.unwrap();
            conn.respond(&req, Response::html("<html/>"))
        });
        assert!(
            String::from_utf8_lossy(&out).contains("Cache-Control: no-store\r\n"),
            "{out:?}"
        );
    }

    #[test]
    fn connection_close_is_honoured() {
        let raw = "GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n";
        let (keep_alive, out) = exchange(raw, |conn| {
            let req = conn.request()?.unwrap();
            conn.respond(&req, Response::status_only(404))
        });
        assert!(!keep_alive);
        assert!(String::from_utf8_lossy(&out).contains("Connection: close\r\n"));
        assert!(String::from_utf8_lossy(&out).contains("Content-Length: 0\r\n"));
    }

    #[test]
    fn a_head_request_sees_the_length_but_not_the_bytes() {
        let raw = "HEAD /eSCL/ScannerIcon HTTP/1.1\r\n\r\n";
        let (_, out) = exchange(raw, |conn| {
            let req = conn.request()?.unwrap();
            conn.respond(&req, Response::ok(MIME_PNG, b"12345".to_vec()))
        });
        let text = String::from_utf8_lossy(&out);
        assert!(text.contains("Content-Length: 5\r\n"), "{text}");
        assert!(!text.contains("12345"), "a HEAD must not carry the body");
    }

    #[test]
    fn a_streamed_response_is_chunk_framed_and_split_at_sixty_four_kib() {
        let payload: Vec<u8> = (0..70_000usize).map(|i| (i % 251) as u8).collect();
        let want = payload.clone();
        let (_, out) = exchange(GET_CAPS, move |conn| {
            let req = conn.request()?.unwrap();
            conn.respond(&req, Response::stream(200, MIME_JPEG, move |w| w.write_all(&want)))
        });
        let at = find(&out, b"\r\n\r\n").expect("header terminator") + 4;
        let (head, body) = out.split_at(at);
        assert!(String::from_utf8_lossy(&head).contains("Transfer-Encoding: chunked\r\n"));
        assert_eq!(decoded(body), payload);
    }

    #[test]
    fn an_empty_stream_still_terminates_the_body() {
        let (_, out) = exchange(GET_CAPS, |conn| {
            let req = conn.request()?.unwrap();
            conn.respond(&req, Response::stream(200, MIME_PDF, |_| Ok(())))
        });
        let at = find(&out, b"\r\n\r\n").expect("header terminator");
        let body = &out[at + 4..];
        assert_eq!(body, b"0\r\n\r\n");
    }

    /// The failure 2026-12-27 22:54 actually was: the row pipeline panicked partway through a
    /// page. What has to survive that is the framing — the client gets a short page it can read
    /// rather than a reset it retries once a second — and the reason, which has to reach the
    /// journal instead of the thread that died with it.
    #[test]
    fn a_body_that_panics_ends_the_message_and_names_the_panic() {
        let (said, out) = exchange(GET_CAPS, |conn| {
            let req = conn.request()?.unwrap();
            let response = Response::stream(200, MIME_JPEG, |w| {
                w.write_all(&[7u8; 4096])?;
                panic!("len is 2550 but the index is 2550");
            });
            Ok(match conn.respond(&req, response) {
                Ok(_) => String::new(),
                Err(e) => e.to_string(),
            })
        });
        assert!(
            said.contains("the response body panicked: len is 2550 but the index is 2550"),
            "{said}"
        );
        let at = find(&out, b"\r\n\r\n").expect("header terminator") + 4;
        assert_eq!(decoded(&out[at..]), vec![7u8; 4096]);
    }

    /// Walk the chunk framing, so the assertions are about bytes and not about
    /// how `Chunked` happens to write them.
    fn decoded(mut body: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        loop {
            let Some(end) = find(body, b"\r\n") else {
                panic!("chunk size line not terminated in {}", String::from_utf8_lossy(body));
            };
            let size = usize::from_str_radix(std::str::from_utf8(&body[..end]).unwrap().trim(), 16).unwrap();
            if size == 0 {
                assert_eq!(&body[end + 2..], b"\r\n", "last chunk must be empty");
                return out;
            }
            out.extend_from_slice(&body[end + 2..end + 2 + size]);
            body = &body[end + 2 + size..];
            assert!(body.starts_with(b"\r\n"), "chunk must end with CRLF");
            body = &body[2..];
        }
    }

    fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
        (0..=hay.len().saturating_sub(needle.len())).find(|i| &hay[*i..*i + needle.len()] == needle)
    }

    #[test]
    fn methods_are_recognised() {
        assert_eq!(Method::parse("GET"), Some(Method::Get));
        assert_eq!(Method::parse("DELETE"), Some(Method::Delete));
        assert_eq!(Method::parse("TRACE"), None);
    }

    #[test]
    fn airscan_is_detected_case_insensitively() {
        let req = Request {
            method: Method::Post,
            uri: "/eSCL/ScanJobs".into(),
            version: (1, 1),
            headers: vec![(
                "user-agent".into(),
                "sane-airscan/0.99 (CFNetwork/1.0)".into(),
            )],
            body: Vec::new(),
            peer: None,
        };
        assert!(req.is_airscan());
        assert_eq!(req.header("User-Agent").unwrap(), "sane-airscan/0.99 (CFNetwork/1.0)");
    }

    #[test]
    fn header_lookup_ignores_the_case_of_the_name() {
        let req = Request {
            method: Method::Get,
            uri: "/".into(),
            version: (1, 1),
            headers: vec![("content-type".into(), "text/xml".into())],
            body: Vec::new(),
            peer: None,
        };
        assert_eq!(req.header("Content-Type"), Some("text/xml"));
        assert_eq!(req.header("CONTENT-TYPE"), Some("text/xml"));
        assert_eq!(req.header("Accept"), None);
    }

    #[test]
    fn title_case_restores_canonical_header_names() {
        assert_eq!(title_case("content-type"), "Content-Type");
        assert_eq!(title_case("x-online-host"), "X-Online-Host");
    }
}
