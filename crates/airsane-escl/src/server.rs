//! Routing: the eSCL URL space and the accept loop that serves it.
//!
//! Mirrors `Server::onRequest` / `handleScannerRequest`: a scanner answers under
//! `base + uri`, the administrative pages under `base`, and everything else is a
//! bare 404 — including the empty-path requests that some clients send, which is
//! what keeps the log readable.

use crate::http::{Conn, Method, Request, Response};
use crate::page::{self, ScannerLinks};
use crate::scanner::{Model, Scanner};
use std::io;
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// The C++ daemon's port; the Rust one defaults elsewhere so both can run while
/// this is validated against real hardware.
pub const DEFAULT_PORT: u16 = 8091;

/// How often the accept loop wakes to notice a reload request.
const POLL: Duration = Duration::from_millis(500);

/// How the daemon presents itself in the URLs it hands back to a client. M6
/// fills these from `airsane.conf`; the defaults are what the C++ daemon uses
/// when run without options.
pub struct Config {
    pub port: u16,
    pub base_path: String,
    /// Short hostname, as `gethostname` answers — it goes into AdminURI.
    pub hostname: String,
    /// Upstream only advertises the admin page when `--webinterface` is on.
    pub webinterface: bool,
    pub icon: Option<Vec<u8>>,
}

/// Upstream binds one socket per local address (its `--interface=*` expands to
/// every address the box happens to have, IPv4 and IPv6 alike). A router reboot
/// takes that apart: the dynamic IPv6 global address is withdrawn and the rebind
/// answers `EADDRNOTAVAIL`. One wildcard IPv6 socket serves both families and
/// every address that appears later, so the listener never tracks the list — and
/// an IPv4-only host still gets a listener.
fn bind(port: u16) -> io::Result<TcpListener> {
    match TcpListener::bind(("::", port)) {
        // Dual-stack unless `net.ipv6.bindv6only` says otherwise, in which case
        // the IPv4 half is simply missing rather than fatal.
        Ok(listener) => Ok(listener),
        Err(e6) => TcpListener::bind(("0.0.0.0", port)).map_err(|e4| {
            io::Error::other(format!(
                "cannot bind [::]:{port}: {e6}; cannot bind 0.0.0.0:{port}: {e4}"
            ))
        }),
    }
}

pub struct Server {
    base_path: String,
    scanners: Vec<Arc<Scanner>>,
    icon: Option<Vec<u8>>,
    /// Set by `/reset`; the accept loop turns it into a reload.
    reload: Arc<AtomicBool>,
}

impl Server {
    /// `Err` lists the devices that could not be described, so the caller can
    /// log them the way upstream logs `error: missing SANE parameter`.
    pub fn new(config: &Config, models: Vec<Model>) -> (Server, Vec<String>) {
        let base_path = trim_slash(&config.base_path);
        let reload = Arc::new(AtomicBool::new(false));
        let mut skipped = Vec::new();
        let mut scanners: Vec<Arc<Scanner>> = Vec::new();
        for model in models {
            let name = model.info.name.clone();
            // Two identical devices share backend prefix, vendor and model, so
            // the counter in the stable name has to keep climbing — otherwise
            // both would advertise one UUID. Upstream starts it at one.
            let mut instance = 1;
            let scanner = loop {
                match Scanner::new(model.clone(), &base_path, instance) {
                    Err(e) => {
                        skipped.push(format!("{name}: {e}"));
                        break None;
                    }
                    Ok(candidate) => {
                        if scanners
                            .iter()
                            .any(|s| s.stable_name() == candidate.stable_name())
                        {
                            instance += 1;
                        } else {
                            break Some(candidate);
                        }
                    }
                }
            };
            let Some(mut scanner) = scanner else { continue };
            scanner.set_uri(scanners.len());
            if config.webinterface {
                let mut url = format!(
                    "http://{}:{}{}{}",
                    config.hostname, config.port, base_path, scanner.uri()
                );
                scanner.set_admin_url(&url);
                if config.icon.is_some() {
                    url.push_str("/ScannerIcon");
                    scanner.set_icon_url(&url);
                }
            }
            scanners.push(Arc::new(scanner));
        }
        (
            Server {
                base_path,
                scanners,
                icon: config.icon.clone(),
                reload,
            },
            skipped,
        )
    }

    pub fn scanners(&self) -> &[Arc<Scanner>] {
        &self.scanners
    }

    pub fn reload_pending(&self) -> bool {
        self.reload.load(Ordering::SeqCst)
    }

    /// Serve until the socket fails or a client asks for a reload. `Ok(true)`
    /// means the caller should re-read its configuration and start over, which
    /// is what the C++ daemon does by killing itself with `SIGHUP`.
    pub fn listen(config: &Config, models: Vec<Model>) -> io::Result<bool> {
        let (server, skipped) = Server::new(config, models);
        for reason in &skipped {
            eprintln!("airsand: skipping {reason}");
        }
        let server = Arc::new(server);
        let listener = bind(config.port)?;
        // Accepted sockets inherit nonblocking mode; each thread clears it.
        listener.set_nonblocking(true)?;
        eprintln!(
            "airsand: {} scanner(s) on :{} under {}",
            server.scanners.len(),
            config.port,
            if server.base_path.is_empty() { "/" } else { &server.base_path }
        );
        loop {
            if server.reload_pending() {
                return Ok(true);
            }
            match listener.accept() {
                Ok((stream, peer)) => {
                    let server = Arc::clone(&server);
                    thread::Builder::new()
                        // A scan buffers a page, not a heap; 2 MB of stack is
                        // plenty and 931 MB of RAM needs the threads to be cheap.
                        .stack_size(2 * 1024 * 1024)
                        .spawn(move || {
                            if let Err(e) = server.connection(stream) {
                                match e.kind() {
                                    io::ErrorKind::UnexpectedEof
                                    | io::ErrorKind::TimedOut
                                    | io::ErrorKind::ConnectionReset
                                    | io::ErrorKind::BrokenPipe => {}
                                    _ => eprintln!("airsand: {peer}: {e}"),
                                }
                            }
                        })?;
                }
                Err(ref e) if e.kind() == io::ErrorKind::WouldBlock => thread::sleep(POLL),
                Err(e) => return Err(e),
            }
        }
    }

    fn connection(&self, stream: TcpStream) -> io::Result<()> {
        stream.set_nonblocking(false)?;
        let mut conn = Conn::new(stream)?;
        while let Some(request) = conn.request()? {
            let response = self.handle(&request);
            if !conn.respond(&request, response)? {
                break;
            }
        }
        Ok(())
    }

    pub fn handle(&self, request: &Request) -> Response {
        let path = request.uri.split(['?', '#']).next().unwrap_or("");
        if self.is_index(path) {
            let links: Vec<ScannerLinks> = self
                .scanners
                .iter()
                .map(|s| ScannerLinks {
                    make_and_model: s.make_and_model().to_string(),
                    device_name: s.device_name().to_string(),
                })
                .collect();
            return Response::html(page::main_page(&self.base_path, &links));
        }
        if path == format!("{}/reset", self.base_path) {
            self.reload.store(true, Ordering::SeqCst);
            // Upstream asks the browser to wait for systemd to bring the daemon
            // back, then returns to the index.
            return Response::status_only(200).with_header("refresh", "5; url=/");
        }
        // The longest prefix wins, so a second scanner under /<uuid> is not
        // swallowed by the first one's /eSCL.
        for scanner in &self.scanners {
            let prefix = scanner.path();
            if path == prefix || path.strip_prefix(&prefix).is_some_and(|rest| rest.starts_with('/'))
            {
                return self.route(scanner, request, path[prefix.len()..].trim_start_matches('/'));
            }
        }
        Response::not_found()
    }

    /// Upstream compares against `mBasePath + "/"`, so a request line with an
    /// empty target is *not* the index page — it is one of the bare 404s.
    fn is_index(&self, path: &str) -> bool {
        if self.base_path.is_empty() {
            path == "/"
        } else {
            path == self.base_path
                || path == format!("{}/", self.base_path)
                || path == format!("/{}/", self.base_path)
        }
    }

    fn route(&self, scanner: &Arc<Scanner>, request: &Request, tail: &str) -> Response {
        match (request.method, tail) {
            (Method::Get, "") | (Method::Get, "/") => {
                Response::html(page::scanner_page(scanner))
            }
            (Method::Get, "ScannerCapabilities") => Response::xml(scanner.capabilities_xml()),
            (Method::Get, "ScannerStatus") => Response::xml(scanner.status_xml("Idle")),
            (Method::Get, "ScannerIcon") => match &self.icon {
                Some(png) => Response::ok("image/png", png.clone()),
                None => Response::not_found(),
            },
            // M3 replaces this with a real job: parse ScanSettings, take the
            // device, answer 201 with the job's URL.
            (Method::Post, "ScanJobs") => Response::status_only(501),
            _ => Response::not_found(),
        }
    }
}

fn trim_slash(path: &str) -> String {
    match path {
        "" | "/" => String::new(),
        p => p.trim_end_matches('/').to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::scanner::fixture;

    fn server() -> Server {
        Server::new(&config(""), vec![fixture::l3210()]).0
    }

    fn config(base: &str) -> Config {
        Config {
            port: 8091,
            base_path: base.into(),
            hostname: "printer".into(),
            webinterface: true,
            icon: None,
        }
    }

    #[test]
    fn admin_and_icon_urls_point_at_the_running_daemon() {
        let mut config = config("");
        config.icon = Some(vec![0x89, b'P', b'N', b'G']);
        let server = Server::new(&config, vec![fixture::l3210()]).0;
        let caps = server.scanners()[0].capabilities_xml();
        assert!(
            caps.contains("<scan:AdminURI>http://printer:8091/eSCL</scan:AdminURI>"),
            "{caps}"
        );
        assert!(
            caps.contains("<scan:IconURI>http://printer:8091/eSCL/ScannerIcon</scan:IconURI>"),
            "{caps}"
        );
    }

    #[test]
    fn a_scanner_without_an_icon_does_not_advertise_one() {
        let server = Server::new(&config(""), vec![fixture::l3210()]).0;
        assert!(!server.scanners()[0].capabilities_xml().contains("IconURI"));
    }

    #[test]
    fn two_identical_devices_get_distinct_names_and_urls() {
        let (server, _) = Server::new(&config(""), vec![fixture::l3210(), fixture::l3210()]);
        let names: Vec<String> = server
            .scanners()
            .iter()
            .map(|s| s.stable_name().to_string())
            .collect();
        assert_eq!(names, ["epsonscan2:EPSON L3210 Series:1", "epsonscan2:EPSON L3210 Series:2"]);
        let uuids: Vec<String> = server.scanners().iter().map(|s| s.uuid()).collect();
        assert_ne!(uuids[0], uuids[1], "{uuids:?}");
        // The second one moves under its own UUID so both stay reachable.
        assert_eq!(server.scanners()[1].uri(), format!("/{}", uuids[1]));
    }

    fn get(uri: &str) -> Request {
        Request {
            method: Method::Get,
            uri: uri.into(),
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    #[test]
    fn capabilities_are_served_as_xml() {
        let response = server().handle(&get("/eSCL/ScannerCapabilities"));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("text/xml"));
    }

    #[test]
    fn the_scanner_index_is_html_and_reports_the_device() {
        let response = server().handle(&get("/eSCL"));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
    }

    #[test]
    fn status_answers_even_with_no_job_running() {
        let response = server().handle(&get("/eSCL/ScannerStatus"));
        assert_eq!(response.status, 200);
    }

    #[test]
    fn the_root_lists_the_scanners() {
        let response = server().handle(&get("/"));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
    }

    #[test]
    fn an_unknown_or_empty_path_is_a_bare_404() {
        for uri in ["", "/eSCL/ScannerFonts", "/eSCLX/ScannerCapabilities", "/printer/1"] {
            let response = server().handle(&get(uri));
            assert_eq!(response.status, 404, "{uri}");
        }
    }

    #[test]
    fn a_missing_icon_is_not_an_error_page() {
        let response = server().handle(&get("/eSCL/ScannerIcon"));
        assert_eq!(response.status, 404);
    }

    #[test]
    fn scan_jobs_is_recognised_before_it_is_implemented() {
        let request = Request {
            method: Method::Post,
            uri: "/eSCL/ScanJobs".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert_eq!(server().handle(&request).status, 501);
    }

    #[test]
    fn reset_asks_for_a_reload_instead_of_serving_a_page() {
        let server = server();
        let response = server.handle(&get("/reset"));
        assert_eq!(response.status, 200);
        assert!(server.reload_pending());
        assert!(response
            .extra
            .iter()
            .any(|(n, v)| n == "refresh" && v.contains("url=/")));
    }

    #[test]
    fn a_query_string_does_not_hide_a_scanner_endpoint() {
        let response = server().handle(&get("/eSCL/ScannerCapabilities?x=1"));
        assert_eq!(response.status, 200);
    }

    #[test]
    fn a_second_scanner_moves_out_from_under_the_compatible_path() {
        let (server, _) = Server::new(&config(""), vec![fixture::l3210(), fixture::stub()]);
        let paths: Vec<String> = server.scanners.iter().map(|s| s.path()).collect();
        assert_eq!(paths[0], "/eSCL");
        assert!(paths[1].starts_with("/"), "{paths:?}");
        assert_ne!(paths[0], paths[1]);
        // Both still answer.
        assert_eq!(
            server.handle(&get(&format!("{}/ScannerStatus", paths[1]))).status,
            200
        );
    }

    #[test]
    fn a_device_that_cannot_be_described_is_reported_not_served() {
        let (server, skipped) = Server::new(&config(""), vec![fixture::model("bad:dev", Vec::new())]);
        assert!(server.scanners().is_empty());
        assert_eq!(skipped.len(), 1);
        assert!(skipped[0].contains("resolution"), "{skipped:?}");
    }

    #[test]
    fn a_base_path_moves_everything_below_it() {
        let server = Server::new(&config("/airsane"), vec![fixture::l3210()]).0;
        assert_eq!(
            server.handle(&get("/airsane/eSCL/ScannerCapabilities")).status,
            200
        );
        assert_eq!(server.handle(&get("/eSCL/ScannerCapabilities")).status, 404);
        assert_eq!(server.handle(&get("/airsane")).status, 200);
    }
}
