//! Minimal HTTP/1.1 for the eSCL endpoints.
//!
//! Deliberately synchronous and thread-per-connection: the scan pipeline blocks
//! on `sane_read`, so an async runtime would only add a blocking bridge. What
//! this must get right is the framing eSCL clients rely on — `Content-Length`
//! for documents, chunked transfer for pages, and `Connection: keep-alive` so a
//! phone does not reconnect for every NextDocument poll.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::time::Duration;

pub const MIME_PDF: &str = "application/pdf";
pub const MIME_JPEG: &str = "image/jpeg";
pub const MIME_PNG: &str = "image/png";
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
}

pub struct Request {
    pub method: Method,
    /// The request target, percent-decoding left to the router.
    pub uri: String,
    pub(crate) headers: Vec<(String, String)>,
    pub body: Vec<u8>,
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
            headers: Vec::new(),
            body,
        }
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        let name = name.to_ascii_lowercase();
        self.headers
            .iter()
            .find(|(k, _)| k == &name)
            .map(|(_, v)| v.as_str())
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

    pub fn not_found() -> Response {
        Response::status_only(404)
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
}

const REASON: &[(u16, &str)] = &[
    (200, "OK"),
    (201, "Created"),
    (400, "Bad Request"),
    (403, "Forbidden"),
    (404, "Not Found"),
    (405, "Method Not Allowed"),
    (409, "Conflict"),
    (413, "Payload Too Large"),
    (500, "Internal Server Error"),
    (503, "Service Unavailable"),
];

fn reason(status: u16) -> &'static str {
    REASON
        .iter()
        .find(|(code, _)| *code == status)
        .map(|(_, text)| *text)
        .unwrap_or("Unknown")
}

/// One keep-alive connection. Owns both halves of the socket so a long chunked
/// body cannot starve the reader.
pub struct Conn {
    reader: BufReader<TcpStream>,
    writer: TcpStream,
    peer: String,
}

impl Conn {
    pub fn new(stream: TcpStream) -> io::Result<Conn> {
        let _ = stream.set_nodelay(true);
        let _ = stream.set_read_timeout(Some(IDLE_TIMEOUT));
        let _ = stream.set_write_timeout(Some(IDLE_TIMEOUT));
        let peer = stream.peer_addr().map(|a| a.to_string()).unwrap_or_default();
        Ok(Conn {
            reader: BufReader::new(stream.try_clone()?),
            writer: stream,
            peer,
        })
    }

    pub fn peer(&self) -> &str {
        &self.peer
    }

    /// `None` means the peer closed the connection between requests.
    pub fn request(&mut self) -> io::Result<Option<Request>> {
        let mut line = String::new();
        if self.reader.read_line(&mut line)? == 0 {
            return Ok(None);
        }
        let mut parts = line.trim_end().split_whitespace();
        let (Some(method), Some(uri)) = (parts.next(), parts.next()) else {
            return Ok(None);
        };
        let Some(method) = Method::parse(method) else {
            self.write_simple(405)?;
            return Ok(None);
        };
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
            self.write_simple(413)?;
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
            headers,
            body,
        }))
    }

    pub fn respond(&mut self, request: &Request, response: Response) -> io::Result<bool> {
        let keep_alive = !request.wants_close() && request.method != Method::Options;
        let mut head = format!(
            "HTTP/1.1 {} {}\r\nServer: AirSane\r\nConnection: {}\r\n",
            response.status,
            reason(response.status),
            if keep_alive { "keep-alive" } else { "close" }
        );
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
            Body::Stream(write) => {
                head.push_str("Transfer-Encoding: chunked\r\n\r\n");
                self.writer.write_all(head.as_bytes())?;
                if request.method == Method::Head {
                    self.writer.write_all(b"0\r\n\r\n")?;
                } else {
                    let mut chunked = Chunked::new(&mut self.writer);
                    write(&mut chunked)?;
                    chunked.finish()?;
                }
            }
        }
        self.writer.flush()?;
        Ok(keep_alive)
    }

    fn write_simple(&mut self, status: u16) -> io::Result<()> {
        self.writer.write_all(
            format!(
                "HTTP/1.1 {status} {}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                reason(status)
            )
            .as_bytes(),
        )?;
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
        assert!(req.body.is_empty());
        assert_eq!(req.header("host"), Some("printer"));
        assert!(req.is_airscan());
    }

    #[test]
    fn a_post_body_is_read_up_to_content_length() {
        let raw = "POST /eSCL/ScanJobs HTTP/1.1\r\nContent-Length: 11\r\nContent-Type: text/xml\r\n\r\n<?xml?><x/>";
        let (req, _) = exchange(raw, |conn| conn.request());
        let req = req.expect("request");
        assert_eq!(req.method, Method::Post);
        assert_eq!(req.body, b"<?xml?><x/>");
    }

    #[test]
    fn an_unsupported_method_is_refused_and_the_connection_dropped() {
        let (req, out) = exchange("TRACE / HTTP/1.1\r\n\r\n", |conn| conn.request());
        assert!(req.is_none());
        assert!(String::from_utf8_lossy(&out).starts_with("HTTP/1.1 405 "));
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
            headers: vec![(
                "user-agent".into(),
                "sane-airscan/0.99 (CFNetwork/1.0)".into(),
            )],
            body: Vec::new(),
        };
        assert!(req.is_airscan());
        assert_eq!(req.header("User-Agent").unwrap(), "sane-airscan/0.99 (CFNetwork/1.0)");
    }

    #[test]
    fn header_lookup_ignores_the_case_of_the_name() {
        let req = Request {
            method: Method::Get,
            uri: "/".into(),
            headers: vec![("content-type".into(), "text/xml".into())],
            body: Vec::new(),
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
