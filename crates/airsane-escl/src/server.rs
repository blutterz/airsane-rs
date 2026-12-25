//! Routing: the eSCL URL space and the accept loop that serves it.
//!
//! Mirrors `Server::onRequest` / `handleScannerRequest`: a scanner answers under
//! `base + uri`, the administrative pages under `base`, and everything else is a
//! bare 404 — including the empty-path requests that some clients send, which is
//! what keeps the log readable.

use crate::http::{Conn, Method, Request, Response};
use crate::form::{self, Form};
use crate::job;
use crate::page::{self, ScannerLinks};
use crate::scanner::{Model, Scanner};
use airsane_config::OptionsFile;
use std::io;
use std::io::ErrorKind::{
    BrokenPipe, ConnectionReset, TimedOut, UnexpectedEof, WouldBlock,
};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

/// The port this daemon defaults to while the C++ one owns the C++ daemon's port,
/// so that both can answer at once and be compared against real hardware. Not the
/// config default: `airsane_config::DEFAULT_PORT` is 8090, which is what the daemon
/// should listen on once it replaces that one.
pub const SIDE_BY_SIDE_PORT: u16 = 8091;

/// How often the accept loop wakes to notice a reload request.
const POLL: Duration = Duration::from_millis(500);

/// How the daemon presents itself in the URLs it hands back to a client. The
/// binary fills these from the command line and from `/etc/airsane`; the defaults
/// are what the C++ daemon uses when run without options.
pub struct Config {
    pub port: u16,
    pub base_path: String,
    /// Short hostname, as `gethostname` answers — it goes into AdminURI.
    pub hostname: String,
    /// Upstream only advertises the admin page when `--webinterface` is on.
    pub webinterface: bool,
    /// The `--icon=` file, read. It wins over the one `options.conf` names for a
    /// device, which is the whole reason the flag exists.
    pub icon: Option<Vec<u8>>,
    /// `/etc/airsane/options.conf`, so that each scanner is described, announced
    /// and written to the way the file says for that scanner.
    pub options: OptionsFile,
    /// How long a ticket nobody came back for keeps the scanner it took.
    pub job_timeout: std::time::Duration,
    /// `_uscans._tcp` instead of `_uscan._tcp`, which is upstream's
    /// `--announce-secure` and needs TLS on the port we do not serve.
    pub mdns_secure: bool,
    /// Who is answered. `None` is a daemon with no access file, which answers
    /// anybody — the same thing an empty `access.conf` means.
    pub gate: Option<Arc<dyn Gate>>,
}

/// The part of `access.conf` a server needs: a decision per peer, made before a
/// single byte is read from the socket.
///
/// Refusal is silent on the wire. Upstream closes the connection without a status
/// line, and a client then reports the scanner as unreachable rather than as
/// forbidden, which is the better leak: nothing here tells a stranger what the
/// rules are or that any exist.
pub trait Gate: Send + Sync {
    /// `Some(reason)` refuses the client. The reason is for the log, never for the
    /// socket, and says which line of the file decided.
    fn refusal(&self, peer: std::net::IpAddr) -> Option<String>;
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
    /// What the same scanners ask to be found as, built once alongside the URLs
    /// they are derived from. The daemon hands these to a `Publisher`; an address
    /// change is not a reason to rebuild them, a device list change is.
    services: Vec<airsane_mdns::Service>,
    /// The tickets that have been taken and the pages they still owe.
    jobs: crate::scan::Jobs,
    /// Set by `/reset`; the accept loop turns it into a reload.
    reload: Arc<AtomicBool>,
    gate: Option<Arc<dyn Gate>>,
}

impl Server {
    /// `Err` lists the devices that could not be described, so the caller can
    /// log them the way upstream logs `error: missing SANE parameter`.
    pub fn new(config: &Config, models: Vec<Model>) -> (Server, Vec<String>) {
        Server::build(config, models, None)
    }

    /// As [`Server::new`], with the executable a scan's child is made from.
    ///
    /// Only a test has a reason to name one: it points the whole path — ticket,
    /// child, raster, encoder — at a binary that answers with the stub backend, so
    /// a page can be produced with no scanner in front of anybody. `None` is the
    /// daemon's own executable, which is what serving always wants.
    pub fn with_program(
        config: &Config,
        models: Vec<Model>,
        program: Option<std::path::PathBuf>,
    ) -> (Server, Vec<String>) {
        Server::build(config, models, program)
    }

    fn build(
        config: &Config,
        models: Vec<Model>,
        program: Option<std::path::PathBuf>,
    ) -> (Server, Vec<String>) {
        let base_path = trim_slash(&config.base_path);
        let reload = Arc::new(AtomicBool::new(false));
        let mut skipped = Vec::new();
        let mut scanners: Vec<Arc<Scanner>> = Vec::new();
        for model in models {
            let name = model.info.name.clone();
            // Both names the file can match on, from the device rather than from a
            // session: `device genesys:.*` and `device .* L3210.*` are the same kind
            // of line.
            let options =
                config
                    .options
                    .for_scanner(&name, &format!("{} {}", model.info.vendor, model.info.model));
            let icon = match &config.icon {
                Some(png) => Some(Arc::new(png.clone())),
                None => match options.read_icon() {
                    Ok(png) => png.map(Arc::new),
                    Err((path, e)) => {
                        // Upstream's line, once here instead of once per client.
                        eprintln!("airsand: could not open {}", path.display());
                        eprintln!("airsand: {name}: {e}");
                        None
                    }
                },
            };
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
            scanner.set_options(options, icon);
            if config.webinterface {
                let mut url = format!(
                    "http://{}:{}{}{}",
                    config.hostname, config.port, base_path, scanner.uri()
                );
                scanner.set_admin_url(&url);
                // Advertised only when there is something behind it: upstream checks
                // `iconFile()` is not empty, and a client that is pointed at a 404
                // shows a broken image.
                if scanner.icon().is_some() {
                    url.push_str("/ScannerIcon");
                    scanner.set_icon_url(&url);
                }
            }
            scanners.push(Arc::new(scanner));
        }
        let jobs = match program {
            Some(program) => crate::scan::Jobs::with_program(program, config.job_timeout),
            None => crate::scan::Jobs::new(config.job_timeout),
        };
        // Two scanners of one model otherwise ask for the same record, which is what
        // upstream's `chooseUniquePublishedName` appends " (2)" for. The other case —
        // a name the LAN already has, from the C++ daemon still running — is avahi's
        // collision callback, which renames rather than dropping our scanner.
        let mut services: Vec<airsane_mdns::Service> = scanners
            .iter()
            .map(|s| s.mdns_service(config.port, &config.hostname, config.mdns_secure))
            .collect();
        for at in 1..services.len() {
            let base = services[at].instance.clone();
            if !services[..at].iter().any(|s| s.instance == base) {
                continue;
            }
            let mut n = 2;
            while services[..at]
                .iter()
                .any(|s| s.instance == format!("{base} ({n})"))
            {
                n += 1;
            }
            services[at].instance = format!("{base} ({n})");
        }
        (
            Server {
                base_path,
                scanners,
                services,
                jobs,
                reload,
                gate: config.gate.clone(),
            },
            skipped,
        )
    }

    /// The records discovery is asked for, in scanner order.
    pub fn services(&self) -> &[airsane_mdns::Service] {
        &self.services
    }

    pub fn scanners(&self) -> &[Arc<Scanner>] {
        &self.scanners
    }

    pub fn reload_pending(&self) -> bool {
        self.reload.load(Ordering::SeqCst)
    }

    /// Why this peer is not going to be answered.
    ///
    /// Upstream closes the socket without a word. One line on stderr is worth it
    /// here because the commonest cause is a rule that stopped matching when the
    /// router handed out a new prefix, and a daemon that says nothing turns that
    /// into a scanner that is simply dead.
    fn refusal(&self, peer: std::net::IpAddr) -> Option<String> {
        let reason = self.gate.as_ref()?.refusal(peer)?;
        eprintln!("airsand: {peer}: {reason}");
        Some(reason)
    }

    /// Serve until the socket fails or a client asks for a reload. `Ok(true)`
    /// means the caller should re-read its configuration and start over, which
    /// is what the C++ daemon does by killing itself with `SIGHUP`.
    ///
    /// Split out of building a server so that the caller can put this daemon's
    /// scanners on mDNS between the two: the announcement has to be up before the
    /// first client is answered, and withdrawn when this returns.
    pub fn serve(self: &Arc<Server>, port: u16) -> io::Result<bool> {
        let listener = bind(port)?;
        // Accepted sockets inherit nonblocking mode; each thread clears it.
        listener.set_nonblocking(true)?;
        eprintln!(
            "airsand: {} scanner(s) on :{} under {}",
            self.scanners.len(),
            port,
            if self.base_path.is_empty() { "/" } else { &self.base_path }
        );
        loop {
            if self.reload_pending() {
                return Ok(true);
            }
            match listener.accept() {
                Ok((stream, peer)) => {
                    // Decided on the address, before anything is read: a refused
                    // client gets no status line and no body, so the scanner reads
                    // as unreachable rather than as guarded.
                    if self.refusal(peer.ip()).is_some() {
                        continue;
                    }
                    let server = Arc::clone(self);
                    thread::Builder::new()
                        // A scan buffers a page, not a heap; 2 MB of stack is
                        // plenty and 931 MB of RAM needs the threads to be cheap.
                        .stack_size(2 * 1024 * 1024)
                        .spawn(move || {
                            if let Err(e) = server.connection(stream) {
                                match e.kind() {
                                    // A client that goes quiet is the normal case:
                                    // a phone that gives up mid-poll, a browser
                                    // prefetch that never reads the body. Linux
                                    // reports the socket timeout as EAGAIN.
                                    UnexpectedEof
                                    | TimedOut
                                    | WouldBlock
                                    | ConnectionReset
                                    | BrokenPipe => {}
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
                self.render(scanner, &form::Form::default(), None, None)
            }
            (Method::Get, "ScannerCapabilities") => Response::xml(scanner.capabilities_xml()),
            // The page's own two buttons. Both are the same job a client would post,
            // built from the fields the browser sent; what differs is what happens to
            // the document, and that is in `scan`.
            (Method::Post, "") | (Method::Post, "/") => {
                self.scan(scanner, &Form::parse(&request.body))
            }
            (Method::Get, "ScannerStatus") => {
                let device = scanner.device_name();
                let state = self.jobs.state(device);
                Response::xml(scanner.status_xml(state, &self.jobs.status(device, &scanner.path())))
            }
            (Method::Get, "ScannerIcon") => match scanner.icon() {
                Some(png) => Response::ok("image/png", png.to_vec()),
                None => Response::not_found(),
            },
            // A ticket becomes a job, and a job becomes the child that holds the
            // device. The scan itself waits for the first `NextDocument`.
            (Method::Post, "ScanJobs") => {
                match self
                    .jobs
                    .take(scanner, job::settings(&request.body), request.header("accept"))
                {
                    Ok(job) => Response::created(&job.uri(&scanner.path())),
                    Err(e) => {
                        match &e {
                            crate::scan::Start::Unsupported(format) => eprintln!(
                                "airsand: {}: cannot deliver {format}",
                                scanner.device_name()
                            ),
                            crate::scan::Start::Unavailable(why) => eprintln!(
                                "airsand: {}: cannot take the device: {why}",
                                scanner.device_name()
                            ),
                            crate::scan::Start::Locked => {}
                        }
                        Response::status_only(e.status())
                    }
                }
            }
            (Method::Delete, "ScanJobs") => {
                self.jobs.purge(scanner.device_name());
                Response::status_only(200)
            }
            (Method::Get, tail) | (Method::Delete, tail)
                if tail.strip_prefix("ScanJobs/").is_some() =>
            {
                let rest = &tail["ScanJobs/".len()..];
                let (id, action) = match rest.split_once('/') {
                    Some((id, action)) => (id, Some(action)),
                    None => (rest, None),
                };
                let Some(job) = self.jobs.find(id) else {
                    return Response::not_found();
                };
                match (request.method, action) {
                    (Method::Get, Some("NextDocument")) => match job.next_document() {
                        Ok(response) => response,
                        Err(e) => Response::status_only(e.status()),
                    },
                    (Method::Delete, None) => {
                        job.cancel();
                        self.jobs.remove(id);
                        Response::status_only(200)
                    }
                    _ => Response::not_found(),
                }
            }
            _ => Response::not_found(),
        }
    }

    /// The scan page for one device, with the choices that stand and the one line the
    /// last post earned.
    fn render(
        &self,
        scanner: &Scanner,
        chosen: &Form,
        note: Option<&str>,
        preview: Option<&str>,
    ) -> Response {
        Response::html(page::scanner_page(&page::View {
            scanner,
            chosen,
            note,
            preview,
            busy: self.jobs.state(scanner.device_name()) == "Processing",
        }))
    }

    /// The page's buttons, all through the door a client uses.
    ///
    /// `form::ticket` turns the posted fields into the same `ScanSettings` a program
    /// would send, and `Jobs::take` hands back the job that holds the device — so a
    /// scan from the page and a scan from Windows differ only in what happens to the
    /// document afterwards. `download` answers with the page itself as an attachment;
    /// `preview` leaves the job for the browser to fetch as an image, because a preview
    /// that takes eight seconds must not hold up the answer that announced it.
    ///
    /// `cancel` is the third one, and it answers the complaint the other two raise: a
    /// scan holds the device for as long as it takes, and the person waiting for it
    /// currently has no way to say that the wait is over.
    ///
    /// Both failures come back as the page with the choices kept and a line saying
    /// what happened: a bare 423 is a scan button that appears to do nothing.
    fn scan(&self, scanner: &Arc<Scanner>, posted: &Form) -> Response {
        if posted.has("cancel") {
            let stopped = self.jobs.stop(scanner.device_name());
            let why = if stopped == 0 {
                "Nothing was scanning.".to_string()
            } else {
                "Stopped. The scanner is free again.".to_string()
            };
            self.log(scanner, &why);
            return self.render(scanner, posted, Some(&why), None);
        }
        let ticket = form::ticket(posted, scanner);
        let job = match self
            .jobs
            .take(scanner, job::settings(ticket.as_bytes()), None)
        {
            Ok(job) => job,
            Err(e) => {
                let why = why_not_started(&e);
                self.log(scanner, &why);
                return self.render(scanner, posted, Some(&why), None);
            }
        };
        if posted.has("preview") {
            let uri = format!("{}/NextDocument", job.uri(&scanner.path()));
            return self.render(scanner, posted, None, Some(&uri));
        }
        match job.next_document() {
            Ok(response) => {
                // The name is upstream's: a person keeps the file, and the extension is
                // the only part of the ticket that survives the download.
                let name = format!(
                    "Scan{}",
                    form::extension(posted.or("DocumentFormat", crate::scanner::MIME_JPEG))
                );
                response.with_header("content-disposition", format!("attachment;filename=\"{name}\""))
            }
            Err(e) => {
                let why = why_not_delivered(&e);
                self.log(scanner, &why);
                self.jobs.remove(job.id());
                self.render(scanner, posted, Some(&why), None)
            }
        }
    }

    fn log(&self, scanner: &Scanner, why: &str) {
        eprintln!("airsand: {}: {why}", scanner.device_name());
    }
}

/// A refusal in the words a person can act on, rather than the status a client can.
fn why_not_started(e: &crate::scan::Start) -> String {
    match e {
        crate::scan::Start::Locked => {
            "The scanner is busy with another job. Wait for it, or stop it below."
                .to_string()
        }
        crate::scan::Start::Unsupported(format) => {
            format!("This scanner cannot deliver {format}. Try another format.")
        }
        crate::scan::Start::Unavailable(why) => {
            format!("The scanner could not be opened: {why}. Check the cable, then reload.")
        }
    }
}

fn why_not_delivered(e: &crate::scan::Refused) -> String {
    match e {
        crate::scan::Refused::Gone => "The scan ended without a page.".to_string(),
        crate::scan::Refused::Conflict => {
            "The scanner has no sheet to give. Load the feeder and try again.".to_string()
        }
        crate::scan::Refused::Unavailable => {
            "The scanner is still working on the previous page.".to_string()
        }
        crate::scan::Refused::Fault => {
            "The scanner refused the scan. Try again in a moment; if it keeps \
             refusing, power-cycle it and reload."
                .to_string()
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
            options: OptionsFile::empty(),
            job_timeout: std::time::Duration::from_secs(120),
            mdns_secure: false,
            gate: None,
        }
    }

    /// The gate is consulted for the address alone, before a request line has been
    /// read, and a server with no gate is a server that answers anybody — which is
    /// what an empty `access.conf` means.
    #[test]
    fn a_refused_peer_is_decided_on_the_address() {
        use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

        /// Answer the loopback, and refuse every other address.
        struct OnlyHost;
        impl Gate for OnlyHost {
            fn refusal(&self, peer: IpAddr) -> Option<String> {
                (!peer.is_loopback())
                    .then_some("refused by access.conf: allow 127.0.0.0/8".to_string())
            }
        }

        let open = Server::new(&config(""), vec![fixture::l3210()]).0;
        let other: IpAddr = "203.0.113.9".parse().unwrap();
        assert_eq!(open.refusal(other), None, "no file, no rules, nobody refused");

        let mut gated = config("");
        gated.gate = Some(Arc::new(OnlyHost));
        let gated = Server::new(&gated, vec![fixture::l3210()]).0;
        assert!(gated.refusal(other).is_some());
        assert_eq!(gated.refusal(IpAddr::from(Ipv4Addr::LOCALHOST)), None);
        assert_eq!(gated.refusal(IpAddr::from(Ipv6Addr::LOCALHOST)), None);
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
        // and the same for the record: one name each, or the second scanner is
        // never seen. `ty` stays the make and model, as upstream leaves it — a
        // client shows the name, and `ty` says what the thing is.
        let announced: Vec<String> = server
            .services()
            .iter()
            .map(|s| s.instance.clone())
            .collect();
        assert_eq!(announced, ["EPSON L3210 Series", "EPSON L3210 Series (2)"]);
        let kinds: Vec<&str> = server
            .services()
            .iter()
            .map(|s| s.txt["ty"].as_str())
            .collect();
        assert_eq!(kinds, ["EPSON L3210 Series", "EPSON L3210 Series"]);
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

    fn post(uri: &str, body: &str) -> Request {
        Request {
            method: Method::Post,
            uri: uri.into(),
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
        }
    }

    /// A ticket naming a format no client of ours has ever asked for is turned
    /// down before the device is touched, so the refusal is the same whether or
    /// not a scanner is plugged in.
    #[test]
    fn a_ticket_for_an_undeliverable_format_is_refused_at_the_door() {
        let server = server();
        let response = server.handle(&post(
            "/eSCL/ScanJobs",
            "<ScanSettings><pwg:DocumentFormat>image/tiff</pwg:DocumentFormat></ScanSettings>",
        ));
        assert_eq!(response.status, 400);
        // A format the capabilities document names is accepted here and encoded per
        // page, which is what upstream does; only a name nobody ever asked for is
        // turned away at the door.
        let response = server.handle(&post(
            "/eSCL/ScanJobs",
            "<ScanSettings><pwg:DocumentFormat>application/pdf</pwg:DocumentFormat></ScanSettings>",
        ));
        assert_ne!(response.status, 400);
    }

    /// The page's button is the same ticket, so a refusal has to arrive as a line
    /// a person reads rather than as a status code nobody renders — and the choices
    /// they made have to survive the trip back, including the one the device does
    /// not offer.
    #[test]
    fn a_refused_post_answers_with_the_page_and_the_choices_kept() {
        let server = server();
        let mut response = server.handle(&post(
            "/eSCL",
            "DocumentFormat=image%2Ftiff&PaperSize=A4+Portrait&Resolution=600+dpi&\
             download=Scan+and+download",
        ));
        assert_eq!(response.status, 200, "a page, not a bare 400");
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
        let html = String::from_utf8(response.drain().expect("the page is a body")).unwrap();
        assert!(html.contains("cannot deliver tiff"), "{html}");
        assert!(
            html.contains("<option value=\"image/tiff\" selected>image/tiff (not offered)"),
            "{html}"
        );
        assert!(html.contains("<option value=\"A4 Portrait\" selected>"), "{html}");
        assert!(html.contains("<option value=\"600 dpi\" selected>"), "{html}");
    }

    /// Pressing Stop when nothing is scanning is the ordinary case — the page was
    /// loaded a minute ago — and it answers with the page and the truth rather than an
    /// error code. Nothing is offered to stop, because there is nothing to stop.
    #[test]
    fn stopping_nothing_says_so() {
        let server = server();
        let mut response = server.handle(&post("/eSCL", "cancel=Stop+and+free+the+scanner"));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
        let html = String::from_utf8(response.drain().expect("the page is a body")).unwrap();
        assert!(html.contains("Nothing was scanning"), "{html}");
        assert!(!html.contains("name=\"cancel\""), "{html}");
    }

    /// A body carrying fields this page never names — a truncated one, a NUL in the
    /// value — is a page pressed with nothing chosen, so the device's own defaults
    /// answer. It is not a 400: nothing a confused client can post is a reason to hand
    /// back a status code with no words on it. The format is one the door refuses,
    /// which is also what keeps this test away from a device that may be plugged in.
    #[test]
    fn fields_the_page_never_names_leave_the_defaults_alone() {
        let server = server();
        let mut response = server.handle(&post(
            "/eSCL",
            "DocumentFormat=image%2Ftiff&Shuffle=yes%00please&Broken",
        ));
        assert_eq!(response.status, 200);
        let html = String::from_utf8(response.drain().expect("a page")).unwrap();
        assert!(html.contains("<form method=\"post\" action=\"/eSCL\""), "{html}");
        assert!(html.contains("<option value=\"Platen\" selected>"), "{html}");
        assert!(html.contains("<option value=\"300 dpi\" selected>"), "{html}");
        assert!(html.contains("cannot deliver tiff"), "{html}");
    }

    /// A device that is not there is answered with the backend's own refusal, and
    /// the daemon stays up. Where the answer arrives depends on the handle: a
    /// process is started before anyone knows the device is missing, so the
    /// refusal waits for the first call; a thread opens on the spot.
    #[test]
    fn a_device_that_is_not_there_is_refused_without_taking_the_daemon_down() {
        let mut model = fixture::l3210();
        model.info.name = "nosuch:gone".into();
        let server = Server::new(&config(""), vec![model]).0;
        let response = server.handle(&post("/eSCL/ScanJobs", "<ScanSettings></ScanSettings>"));
        if cfg!(unix) {
            assert_eq!(response.status, 201);
        } else {
            assert_eq!(response.status, 503);
            // Nothing was left behind to keep the scanner busy.
            assert_eq!(server.jobs.state("nosuch:gone"), "Idle");
            assert_eq!(server.jobs.status("nosuch:gone", "/eSCL").len(), 0);
        }
    }

    #[test]
    fn a_job_nobody_created_answers_404() {
        let server = server();
        for uri in [
            "/eSCL/ScanJobs/00000000-0000-0000-0000-000000000000/NextDocument",
            "/eSCL/ScanJobs/00000000-0000-0000-0000-000000000000",
            "/eSCL/ScanJobs/nonsense/Whatever",
        ] {
            assert_eq!(server.handle(&get(uri)).status, 404, "{uri}");
        }
        // `NextPage` is the PWG spelling the C++ daemon never served, and this one
        // does not invent it: an unknown action under a job is a 404 like any other.
        assert_eq!(
            server
                .handle(&post(
                    "/eSCL/ScanJobs/00000000-0000-0000-0000-000000000000/NextPage",
                    ""
                ))
                .status,
            404
        );
    }

    #[test]
    fn purging_an_empty_job_list_is_not_an_error() {
        let server = server();
        let request = Request {
            method: Method::Delete,
            uri: "/eSCL/ScanJobs".into(),
            headers: Vec::new(),
            body: Vec::new(),
        };
        assert_eq!(server.handle(&request).status, 200);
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
