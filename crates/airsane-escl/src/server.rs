//! Routing: the eSCL URL space and the accept loop that serves it.
//!
//! Mirrors `Server::onRequest` / `handleScannerRequest`: a scanner answers under
//! `base + uri`, and everything else is a bare 404 — including the empty-path requests
//! that some clients send, which is what keeps the log readable. The front end in `ui/` owns
//! `/`; what the daemon keeps for itself is three bare routes — the status page (`status.rs`) at
//! `/status`, the kept lines at `/log`, and the JSON the page reads under `/api/v1`.

use crate::http::{Conn, Method, Request, Response};
use crate::i18n::Lang;
use crate::job;
use crate::scanner::{Model, Scanner};
use crate::status::{self, Entry};
use airsane_config::OptionsFile;
use airsane_log::logln;
use std::io;
use std::io::ErrorKind::{
    BrokenPipe, ConnectionReset, TimedOut, UnexpectedEof, WouldBlock,
};
use std::net::{TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread;
use std::time::Duration;

/// The port this daemon defaults to while the C++ one owns the C++ daemon's port,
/// so that both can answer at once and be compared against real hardware. Not the
/// config default: `airsane_config::DEFAULT_PORT` is 8090, which is what the daemon
/// should listen on once it replaces that one.
pub const SIDE_BY_SIDE_PORT: u16 = 8091;

/// How long the accept loop sleeps between looks at the queue.
///
/// The flags are checked before every look, so this is also the worst-case delay between a
/// `SIGHUP` and the reload that answers it — but the number is here because of what it costs
/// a client, not what it costs a signal. Measured on the box: a request on an already open
/// connection is answered in 1 ms, while getting a connection accepted at all took a steady
/// 433 ms, because an idle loop spends its life asleep on this line and a client that connects
/// after the previous one was served lands in the middle of the same sleep. Twenty
/// milliseconds is fifty syscalls a second, which is nothing beside a child that maps
/// libsane; the accept latency is the page's first impression.
const POLL: Duration = Duration::from_millis(20);

/// Where finished scans are kept unless `--spool=` says otherwise — under the unit's
/// `StateDirectory=airsand`, which systemd creates and hands to `saned` before the
/// daemon runs, so no path in the unit has to name it.
pub const SPOOL_DIR: &str = "/var/lib/airsand/scans";

/// Where `ui/dist` is installed unless `--client-dir=` says otherwise. The same reason
/// as [`SPOOL_DIR`]: the unit names neither path, so installing a new front end is a
/// symlink and a restart rather than an edit to a file under `/etc`.
pub const UI_DIR: &str = "/usr/local/share/airsane-ui";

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
    /// Where `ui/dist` was installed. `None` keeps the built-in page at `/`, which is
    /// the shape a box with no front end installed has.
    pub client_dir: Option<std::path::PathBuf>,
    /// Where finished scans are kept, for the front end's Files page. `None` is no
    /// spool: the API's scan route then says so and eSCL carries on. The path a
    /// daemon actually uses is the CLI's decision, not this struct's — see
    /// [`SPOOL_DIR`].
    pub spool: Option<std::path::PathBuf>,
    /// How much spool the box is allowed to hold.
    pub keep: crate::spool::Keep,
    /// The OCR engine to ask, and in which languages. `None` is no OCR at all: the pipeline
    /// list keeps its shapes, and a client that names the `@:pipeline.ocr` one is refused rather
    /// than half-served. It lives beside the spool rather than on its own because a scan has to
    /// be kept on disk before a child can read it — the pages are files, not buffers.
    pub ocr: Option<crate::ocr::Settings>,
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

    /// Whether who this gate answers depends on which networks the box is standing on.
    ///
    /// It is the gate's own question to answer because it is the only one that knows what the
    /// file said: `allow 192.168.1.0/24` means the same thing whatever the kernel has since,
    /// while `allow local on *` was expanded from the route tables at the moment it was read
    /// and starts lying the moment a prefix moves. A watcher that reloads for the first is
    /// work for nothing, and a daemon that never reloads for the second is the box that
    /// locks its own LAN out after a router reboot.
    fn responds_to_addresses(&self) -> bool {
        false
    }
}

/// Upstream binds one socket per local address (its `--interface=*` expands to
/// every address the box happens to have, IPv4 and IPv6 alike). A router reboot
/// takes that apart: the dynamic IPv6 global address is withdrawn and the rebind
/// answers `EADDRNOTAVAIL`. One wildcard IPv6 socket serves both families and
/// every address that appears later, so the listener never tracks the list — and
/// an IPv4-only host still gets a listener.
pub fn bind(port: u16) -> io::Result<TcpListener> {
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

/// The half of `Config` that describes devices rather than one request, kept so a
/// scanner that came back under a new name can be described again by a process that
/// already holds the socket. Rebinding is the window the C++ daemon dies in, so a
/// reload replaces the device list and nothing else.
#[derive(Clone)]
struct Blueprint {
    base_path: String,
    port: u16,
    /// Short hostname, as it goes into `AdminURI` and the announcement.
    hostname: String,
    webinterface: bool,
    icon: Option<Vec<u8>>,
    mdns_secure: bool,
}

impl Blueprint {
    fn of(config: &Config) -> Blueprint {
        Blueprint {
            base_path: trim_slash(&config.base_path),
            port: config.port,
            hostname: config.hostname.clone(),
            webinterface: config.webinterface,
            icon: config.icon.clone(),
            mdns_secure: config.mdns_secure,
        }
    }
}

/// The device list, as one snapshot. [`Server::swap`] replaces the whole of it, so a
/// request is never routed against half a list.
#[derive(Default)]
struct Serving {
    scanners: Vec<Arc<Scanner>>,
    /// What the same scanners ask to be found as, built alongside the URLs they come
    /// from. Also the record of what discovery is supposed to hold right now, which is
    /// what lets a swap say what to withdraw.
    services: Vec<airsane_mdns::Service>,
}

/// What [`Server::swap`] did, in the two verbs a publisher has.
pub struct Swap {
    /// New or changed records: publish these.
    pub publish: Vec<airsane_mdns::Service>,
    /// Records whose scanner is gone: withdraw these, by instance name.
    pub withdraw: Vec<String>,
    /// Devices the model could not be built for, in upstream's `error: missing SANE
    /// parameter` shape.
    pub skipped: Vec<String>,
    /// Device names that are no longer served, whose tickets were let go.
    pub released: Vec<String>,
}

/// Why the accept loop stopped.
#[derive(Debug, PartialEq, Eq)]
pub enum Stop {
    /// Re-read the files and serve again, on the socket that is already bound.
    Reload,
    /// The supervisor asked for the process back.
    Exit,
}

/// Who asked for the files to be read again, which survives as one number because a reload
/// asked for twice is one reload.
///
/// The journal line says it, and the reason for saying it is this file's own history: a
/// reload that leaves nothing behind is indistinguishable from a signal that was ignored,
/// which is how a broken `SIGHUP` path passed as a working one once already. An operator
/// reading `an address of the box moved` knows the router did something; reading `asked for`
/// knows somebody else did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReloadReason {
    /// `SIGHUP`, and the front end's Reset button, which is a `DELETE /api/v1/context`.
    Asked,
    /// An address appeared or disappeared, and the access rules were written against the
    /// ones the box had when the file was last read.
    Address,
}

impl ReloadReason {
    /// The number the flag carries, and the reverse. Kept to one byte because the ask and the
    /// answer are in different threads and a mutex is not worth it for a word.
    fn code(self) -> u8 {
        match self {
            ReloadReason::Asked => 0,
            ReloadReason::Address => 1,
        }
    }

    fn named(code: u8) -> ReloadReason {
        match code {
            1 => ReloadReason::Address,
            _ => ReloadReason::Asked,
        }
    }

    /// The words the reload line gets.
    pub fn what(&self) -> &'static str {
        match self {
            ReloadReason::Asked => "asked for",
            ReloadReason::Address => "an address of the box moved",
        }
    }
}

/// Describe every device the backend reports, in the order it reports them.
///
/// Split out of [`Server::build`] because a hotplug event has to run it again on a
/// server that is already listening. The identity a client saved is derived here from the
/// model alone — `Scanner::stable_name` drops the USB address, which is the half that
/// moves when a printer is replugged — so re-describing a scanner that came back does not
/// give it a new UUID.
fn describe(
    blueprint: &Blueprint,
    options: &OptionsFile,
    models: Vec<Model>,
) -> (Vec<Arc<Scanner>>, Vec<String>) {
    let mut skipped = Vec::new();
    let mut scanners: Vec<Arc<Scanner>> = Vec::new();
    for model in models {
        let name = model.info.name.clone();
        // Both names the file can match on, from the device rather than from a
        // session: `device genesys:.*` and `device .* L3210.*` are the same kind
        // of line.
        let for_device = options.for_scanner(
            &name,
            &format!("{} {}", model.info.vendor, model.info.model),
        );
        let icon = match &blueprint.icon {
            Some(png) => Some(Arc::new(png.clone())),
            None => match for_device.read_icon() {
                Ok(png) => png.map(Arc::new),
                Err((path, e)) => {
                    // Upstream's line, once here instead of once per client.
                    logln!("could not open {}", path.display());
                    logln!("{name}: {e}");
                    None
                }
            },
        };
        // Two identical devices share backend prefix, vendor and model, so
        // the counter in the stable name has to keep climbing — otherwise
        // both would advertise one UUID. Upstream starts it at one.
        let mut instance = 1;
        let scanner = loop {
            match Scanner::new(model.clone(), &blueprint.base_path, instance) {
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
        scanner.set_options(for_device, icon);
        if blueprint.webinterface {
            let mut url = format!(
                "http://{}:{}{}{}",
                blueprint.hostname, blueprint.port, blueprint.base_path, scanner.uri()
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
    (scanners, skipped)
}

/// What the scanners in this list ask to be found as.
fn announce(blueprint: &Blueprint, scanners: &[Arc<Scanner>]) -> Vec<airsane_mdns::Service> {
    // Two scanners of one model otherwise ask for the same record, which is what
    // upstream's `chooseUniquePublishedName` appends " (2)" for. The other case —
    // a name the LAN already has, from the C++ daemon still running — is avahi's
    // collision callback, which renames rather than dropping our scanner.
    let mut services: Vec<airsane_mdns::Service> = scanners
        .iter()
        .map(|s| {
            s.mdns_service(
                blueprint.port,
                &blueprint.hostname,
                blueprint.mdns_secure,
            )
        })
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
    services
}

pub struct Server {
    blueprint: Blueprint,
    /// `options.conf`, on the assumption that a `SIGHUP` is asked for because it
    /// changed. Per-device, which is why it belongs to the server rather than to a
    /// request.
    options: RwLock<OptionsFile>,
    serving: RwLock<Arc<Serving>>,
    /// The tickets that have been taken and the pages they still owe.
    jobs: crate::scan::Jobs,
    /// Set by `SIGHUP` and by the front end's Reset; the accept loop turns it into a reload.
    reload: Arc<AtomicBool>,
    /// Which of [`ReloadReason`] asked, read back by whoever answers the reload. Beside the
    /// flag rather than inside it because the flag is already a promise to two callers.
    reload_reason: Arc<AtomicU8>,
    /// Set by `SIGTERM`. Not the same flag as `reload`, because a supervisor that
    /// wants the process back must not be answered by a rebuild.
    stop: Arc<AtomicBool>,
    /// Set when a refusal says the name being served is not the name the backend has.
    /// The watcher owns its own timing; this only says *now*.
    probe_now: Arc<AtomicBool>,
    /// Names refused as stale. A ghost device otherwise accepts a ticket and fails it
    /// at the first page, which is the shape a phone retries forever.
    stale: Mutex<Vec<String>>,
    /// Names the backend reports for which no option model could be read. A scanner
    /// somebody else is holding answers `IO_ERROR` to the open, which is an ordinary
    /// Tuesday and not a reason to have no scanner: the device stays a name on this list
    /// until a look reads it, and the list is what tells the watcher a silent uevent
    /// socket is still worth acting on.
    waiting: Mutex<Vec<String>>,
    /// Whether a thread exists that reads `probe_now`. Nothing else makes a quarantine
    /// true: a refusal that promises a re-detection nobody will run is a 503 forever,
    /// which is the failure the quarantine was written to remove.
    watching: AtomicBool,
    gate: RwLock<Option<Arc<dyn Gate>>>,
    /// The installed front end, if there is one. Read-only, fixed at start: a
    /// `--client-dir` that appears later is a restart, and saying so is cheaper than
    /// watching a half-installed tree answer for its own assets.
    client: Option<crate::client::Client>,
    /// Kept scans. `None` when the directory could not be made: the front end's Files
    /// page then answers empty and its scan button says so, while eSCL — which has no
    /// spool and never needed one — carries on. A daemon that refuses to start
    /// because `/var/lib` is read-only is a worse outage than a page with no history.
    spool: Option<crate::spool::Spool>,
    /// The OCR worker, when the daemon was told to have one and the spool it stages pages into
    /// could be made. `None` is the same daemon with the `@:pipeline.ocr` name taken off the list.
    ocr: Option<Arc<crate::ocr::Queue>>,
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
        let blueprint = Blueprint::of(config);
        let (scanners, skipped) = describe(&blueprint, &config.options, models);
        let services = announce(&blueprint, &scanners);
        let jobs = match program {
            Some(program) => crate::scan::Jobs::with_program(program, config.job_timeout),
            None => crate::scan::Jobs::new(config.job_timeout),
        };
        let spool = config.spool.as_ref().and_then(|root| {
            match crate::spool::Spool::open(root.clone(), config.keep) {
                Ok(spool) => {
                    // Retention is not on a timer, because this daemon has no timer
                    // thread and the semantics upstream needed one for
                    // (`purgeinterval`) live in the job list. Sweeping at start and
                    // before every write is the same rule, enforced as often as it can
                    // matter.
                    let dropped = spool.sweep();
                    if dropped > 0 {
                        logln!(
                            "spool {}: dropped {dropped}",
                            root.display()
                        );
                    }
                    Some(spool)
                }
                Err(e) => {
                    logln!(
                        "no spool ({}: {e}); the front end's scan button has \
                         nowhere to put a file, eSCL is unaffected",
                        root.display()
                    );
                    None
                }
            }
        });
        // The OCR worker is made from the spool rather than beside it: a page has to be a file
        // before a child can read it, so a daemon with no spool has no OCR either, and saying so
        // once at start is better than a pipeline name that fails per scan.
        let ocr = match (&config.ocr, &spool) {
            (Some(settings), Some(spool)) => {
                let root = spool.out().join(".ocr");
                match crate::ocr::Queue::start(settings.clone(), &root) {
                    Ok(queue) => {
                        if !queue.found() {
                            logln!(
                                "OCR is asked for and {} is not there; a scan that names \
                                 the ocr pipeline will say so",
                                queue.program().display()
                            );
                        }
                        Some(Arc::new(queue))
                    }
                    Err(e) => {
                        logln!(
                            "no OCR worker ({}: {e}); the ocr pipeline is not offered",
                            root.display()
                        );
                        None
                    }
                }
            }
            (Some(_), None) => {
                logln!(
                    "OCR needs somewhere to keep the pages a child reads; there is no \
                     spool, so the ocr pipeline is not offered"
                );
                None
            }
            (None, _) => None,
        };
        (
            Server {
                blueprint,
                options: RwLock::new(config.options.clone()),
                serving: RwLock::new(Arc::new(Serving { scanners, services })),
                jobs,
                reload: Arc::new(AtomicBool::new(false)),
                reload_reason: Arc::new(AtomicU8::new(ReloadReason::Asked.code())),
                stop: Arc::new(AtomicBool::new(false)),
                probe_now: Arc::new(AtomicBool::new(false)),
                stale: Mutex::new(Vec::new()),
                waiting: Mutex::new(Vec::new()),
                watching: AtomicBool::new(false),
                gate: RwLock::new(config.gate.clone()),
                client: config
                    .client_dir
                    .as_ref()
                    .map(|dir| crate::client::Client::new(dir.clone())),
                spool,
                ocr,
            },
            skipped,
        )
    }

    /// The device list a request is answered from: one clone of one `Arc`, taken before
    /// routing starts, so a swap in the middle of a request cannot move the ground from
    /// under it. Callers outside this file use [`Server::scanners`] and
    /// [`Server::services`], which read the same snapshot.
    fn snapshot(&self) -> Arc<Serving> {
        self.serving
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// The records discovery is asked for, in scanner order.
    pub fn services(&self) -> Vec<airsane_mdns::Service> {
        self.snapshot().services.clone()
    }

    pub fn scanners(&self) -> Vec<Arc<Scanner>> {
        self.snapshot().scanners.clone()
    }

    /// Where the installed front end reads from, which is a thing the About page is
    /// asked to report.
    pub fn client_dir(&self) -> Option<&std::path::Path> {
        self.client.as_ref().map(|client| client.dir())
    }

    /// Where scans are kept, when the daemon was able to make the directory.
    pub fn spool(&self) -> Option<&crate::spool::Spool> {
        self.spool.as_ref()
    }

    /// The OCR worker, when there is one. Shared because a request both asks it to read a page
    /// and reads back the state the Files row shows, and the second happens after the first.
    pub fn ocr(&self) -> Option<&Arc<crate::ocr::Queue>> {
        self.ocr.as_ref()
    }

    /// The jobs this daemon is holding devices for. The API needs it to start a scan
    /// the same way the eSCL surface does, and to take the finished one back out of
    /// the list so a one-shot scan is not a job that occupies the device until the
    /// sweep gets around to it.
    pub fn jobs(&self) -> &crate::scan::Jobs {
        &self.jobs
    }

    /// A ticket that was not accepted: said once, in the journal, with the one action
    /// that differs between the kinds. The eSCL client gets a status and nothing else,
    /// so the words are for the journal and for the front end's notification, which is
    /// the only place a person reads them.
    ///
    /// A device the backend no longer reports is stale, and this is the single place
    /// either protocol notices it: a path that forgot to `note_stale` is a scanner that
    /// stays missing until the next rescan tick.
    pub fn refused(&self, scanner: &Scanner, e: &crate::scan::Start) -> String {
        match e {
            crate::scan::Start::Locked => {
                format!("{} is already scanning for somebody else", scanner.device_name())
            }
            crate::scan::Start::Unsupported(format) => {
                self.log(scanner, &format!("cannot deliver {format}"));
                format!("this daemon cannot deliver {format}")
            }
            crate::scan::Start::Unavailable(why) => {
                self.log(scanner, &format!("cannot take the device: {why}"));
                format!("{} could not be opened: {why}", scanner.device_name())
            }
            crate::scan::Start::Gone(why) => {
                self.log(scanner, &format!("the device is gone: {why}"));
                self.note_stale(scanner.device_name());
                format!(
                    "{} is not answering. Its name was asked about the backend again; \
                     retry after the scan that is running has finished.",
                    scanner.device_name()
                )
            }
        }
    }

    pub fn reload_pending(&self) -> bool {
        self.reload.load(Ordering::SeqCst)
    }

    /// The page's Reset, and `SIGHUP`: stop accepting, let the caller re-read its
    /// files, then serve again on the socket that is already bound.
    pub fn request_reload(&self) {
        self.request_reload_for(ReloadReason::Asked);
    }

    /// The same, with the reason the journal will name.
    pub fn request_reload_for(&self, reason: ReloadReason) {
        self.reload_reason.store(reason.code(), Ordering::SeqCst);
        self.reload.store(true, Ordering::SeqCst);
    }

    /// Why the reload that is being answered was asked for, read once so the next ask starts
    /// from the plain meaning again.
    pub fn take_reload_reason(&self) -> ReloadReason {
        ReloadReason::named(self.reload_reason.swap(ReloadReason::Asked.code(), Ordering::SeqCst))
    }

    /// Whether the rules now in force care which networks the box is on, which is the whole
    /// of what an address watcher has to decide before it interrupts anything.
    ///
    /// Asked per event rather than once at start, because `access.conf` can gain its first
    /// `local on` line while the daemon runs, and the reload that notices the file is the
    /// same one that would then need noticing a second time for the address.
    pub fn gate_follows_addresses(&self) -> bool {
        self.gate
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .is_some_and(|gate| gate.responds_to_addresses())
    }

    /// `SIGTERM`: leave. The announcements go with the process rather than staying on
    /// the LAN pointing at a scanner nobody answers for. Wins over a reload, which a web
    /// button has no business cancelling.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::SeqCst);
    }

    /// The watcher's wake-up flag, for a caller that owns the hotplug thread.
    pub fn probe_now(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.probe_now)
    }

    /// Say that a thread has started that reads [`Server::probe_now`]. Called by the one
    /// that runs it, because a promise about re-detection belongs to the thread rather
    /// than to the command line: a watcher that failed to open its socket still looks, and
    /// a daemon started without one makes nobody.
    pub fn set_watching(&self) {
        self.watching.store(true, Ordering::SeqCst);
    }

    /// The sentence that follows a stale name, and it is only ever *Re-detecting* when
    /// there is somebody to do it.
    fn redetect(&self, lang: Lang) -> String {
        if self.watching.load(Ordering::SeqCst) {
            lang.t("msg.redetect_now")
        } else {
            lang.say("msg.redetect_off", &[("flag", "--hotplug=false")])
        }
    }

    /// Whether leaving has been asked for. A thread that sleeps between looks reads this
    /// so the process can end without waiting on it, and without the surprise of a probe
    /// child being spawned on the way out.
    pub fn stopping(&self) -> bool {
        self.stop.load(Ordering::SeqCst)
    }

    /// Whether any name is being refused right now. The watcher asks this before it
    /// decides that a backend listing it already has nothing to act on: a name under
    /// quarantine is exactly the case where an unchanged list is the answer, because it
    /// says the device is there under the very name this daemon refused to serve.
    pub fn has_stale(&self) -> bool {
        !self.stale.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Whether this device was just refused as a name the backend no longer has.
    pub fn is_stale(&self, device: &str) -> bool {
        self.stale
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .any(|d| d == device)
    }

    /// Refuse `device` until the backend has been asked again, and ask it now.
    pub fn note_stale(&self, device: &str) {
        // Set whether or not a watcher is running: the flag costs nothing to leave up, a
        // daemon that starts watching later should see the reason it was asked, and a
        // refusal that goes unrecorded is one the client will make again anyway.
        self.probe_now.store(true, Ordering::SeqCst);
        if !self.watching.load(Ordering::SeqCst) {
            // And that is the whole of it. Without a thread to answer, a quarantined name
            // is a scanner that answers 503 until somebody restarts the daemon — a
            // self-inflicted version of the exact symptom this is meant to clear. The
            // next request goes to the backend and is refused in its own words.
            return;
        }
        let mut stale = self.stale.lock().unwrap_or_else(|e| e.into_inner());
        if !stale.iter().any(|d| d == device) {
            stale.push(device.to_string());
            logln!("{device}: no longer the device the backend reports; re-detecting");
        }
    }

    /// Which names the backend reports but this daemon cannot describe yet.
    pub fn waiting(&self) -> Vec<String> {
        self.waiting.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// Whether a model is owed anywhere. This is the difference between a box with
    /// nothing attached and a box whose one scanner is busy, and the watcher asks it
    /// before deciding that a quiet event socket means there is nothing left to do.
    pub fn has_waiting(&self) -> bool {
        !self.waiting.lock().unwrap_or_else(|e| e.into_inner()).is_empty()
    }

    /// Replace the owed list with what the latest look found, and give back the names that
    /// came off it. Whether each one is *served* or *gone* is the caller's to know — it
    /// depends on the model list the same look produced — so this only says the name is no
    /// longer owed, and leaves the sentence to whoever has the models in hand.
    pub fn set_waiting(&self, names: &[String]) -> Vec<String> {
        let mut waiting = self.waiting.lock().unwrap_or_else(|e| e.into_inner());
        let settled = waiting
            .iter()
            .filter(|name| !names.iter().any(|owed| owed == *name))
            .cloned()
            .collect();
        *waiting = names.to_vec();
        settled
    }

    /// Describe the devices already served all over again, without opening one of them.
    /// What `SIGHUP` wants after [`Server::set_config`]: the file changed, the scanner
    /// did not, and the models are already in hand.
    pub fn revise(&self) -> Swap {
        let models = self
            .snapshot()
            .scanners
            .iter()
            .map(|s| s.model().clone())
            .collect();
        let swap = self.swap(models);
        // The names were re-described, not asked about, so the quarantine the swap
        // lifted is only honestly lifted by a look that does ask.
        self.probe_now.store(true, Ordering::SeqCst);
        swap
    }

    /// Serve the backend's answer now, in place of the list this server holds.
    ///
    /// No pairing is needed to keep a client's saved entry: the name a phone keyed
    /// itself on is built from the backend prefix and the model *without* the USB
    /// address, so a printer that comes back as `004:006` yields the same UUID and the
    /// same URL as the one it left as. What changes is the SANE name the next job opens,
    /// which is the daemon's business and not the client's. A device that does not come
    /// back at all is withdrawn, and the tickets that held it are released rather than
    /// left to be polled.
    pub fn swap(&self, models: Vec<Model>) -> Swap {
        let previous = self.snapshot();
        let options = self
            .options
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        let (scanners, skipped) = describe(&self.blueprint, &options, models);
        let services = announce(&self.blueprint, &scanners);
        let serving: Vec<&str> = scanners.iter().map(|s| s.device_name()).collect();
        let mut released = Vec::new();
        for scanner in &previous.scanners {
            if !serving.contains(&scanner.device_name()) {
                // Cancels what is live and forgets the rest, so the next `NextDocument`
                // is a 404 with the reason in the journal rather than a 503 forever.
                self.jobs.purge(scanner.device_name());
                released.push(scanner.device_name().to_string());
            }
        }
        let publish: Vec<airsane_mdns::Service> = services
            .iter()
            .filter(|new| {
                !previous
                    .services
                    .iter()
                    .any(|old| old.instance == new.instance && old.txt == new.txt)
            })
            .cloned()
            .collect();
        let withdraw: Vec<String> = previous
            .services
            .iter()
            .filter(|old| {
                !services
                    .iter()
                    .any(|new| new.instance == old.instance && new.txt == old.txt)
            })
            .map(|old| old.instance.clone())
            .collect();
        *self.serving.write().unwrap_or_else(|e| e.into_inner()) = Arc::new(Serving {
            scanners,
            services,
        });
        // The look that produced this list is the authority the refusals were waiting
        // on, whatever it concluded about each name.
        self.stale.lock().unwrap_or_else(|e| e.into_inner()).clear();
        Swap {
            publish,
            withdraw,
            skipped,
            released,
        }
    }

    /// Put re-read files back onto a server that is already listening: `SIGHUP` reads
    /// them, the device list stays until the watcher says otherwise.
    pub fn set_config(&self, config: &Config) {
        *self.options.write().unwrap_or_else(|e| e.into_inner()) = config.options.clone();
        *self.gate.write().unwrap_or_else(|e| e.into_inner()) = config.gate.clone();
    }

    /// Why this peer is not going to be answered.
    ///
    /// Upstream closes the socket without a word. One line on stderr is worth it
    /// here because the commonest cause is a rule that stopped matching when the
    /// router handed out a new prefix, and a daemon that says nothing turns that
    /// into a scanner that is simply dead.
    fn refusal(&self, peer: std::net::IpAddr) -> Option<String> {
        let reason = self
            .gate
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()?
            .refusal(peer)?;
        logln!("{peer}: {reason}");
        Some(reason)
    }

    /// Serve until the socket fails, a reload is asked for, or the supervisor wants the
    /// process back. The listener belongs to the caller, which is the point: an address
    /// change, a `SIGHUP`, or a scanner that came and went leaves the socket bound to
    /// the wildcard, with nothing to rebind and no window in which a client meets a
    /// closed port.
    ///
    /// `Stop::Reload` asks the caller to re-read its files and call this again on the
    /// same listener. `Stop::Exit` says to withdraw the announcements and return.
    pub fn serve(self: &Arc<Server>, listener: &TcpListener) -> io::Result<Stop> {
        // Accepted sockets inherit nonblocking mode; each thread clears it.
        listener.set_nonblocking(true)?;
        let serving = self.snapshot();
        logln!(
            "{} scanner(s) on :{} under {}",
            serving.scanners.len(),
            self.blueprint.port,
            if self.blueprint.base_path.is_empty() { "/" } else { &self.blueprint.base_path }
        );
        loop {
            if self.stop.load(Ordering::SeqCst) {
                return Ok(Stop::Exit);
            }
            if self.reload_pending() {
                self.reload.store(false, Ordering::SeqCst);
                return Ok(Stop::Reload);
            }
            match listener.accept() {
                Ok((stream, peer)) => {
                    // Decided on the address, before anything is read: a refused
                    // client gets no status line and no body, so the scanner reads
                    // as unreachable rather than as guarded.
                    if self.refusal(crate::http::client_addr(peer.ip())).is_some() {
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
                                    _ => logln!("{peer}: {e}"),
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
        let serving = self.snapshot();
        let lang = Lang::negotiate(request);
        let path = request.uri.split(['?', '#']).next().unwrap_or("");
        // The front end and its API come first, because they own `/`. A box that has no
        // `ui/dist` installed — which on this build means nothing found at `UI_DIR` — gets
        // the status page there instead, so the answer to "is it up" never depends on the
        // front end being there to give it. An empty request target is not `/`: upstream
        // answers that one with a bare 404, and the test below keeps the difference.
        if path == "/" {
            if matches!(request.method, Method::Get | Method::Head) {
                if let Some(client) = self.client.as_ref() {
                    if let Some(index) = client.index() {
                        return index;
                    }
                }
            }
            return match request.method {
                Method::Get | Method::Head => self.page(request, lang, Kind::Index),
                _ => Response::status_only(405),
            };
        }
        if path == "/api/v1" || path.starts_with("/api/v1/") {
            let tail = path.strip_prefix("/api/v1/").unwrap_or("");
            return match request.method {
                Method::Get | Method::Head | Method::Post | Method::Put | Method::Delete => {
                    crate::api::handle(self, request, tail)
                }
                _ => Response::status_only(405),
            };
        }
        // Each scanner is mounted at its own path (`scanner.rs:set_uri` — `/eSCL` for the
        // first, `/<uuid>` after it), and the answer at that path is the one status page
        // naming every device: which of them a person meant is the device's own URL doing.
        if self.is_index(path) {
            return self.page(request, lang, Kind::Index);
        }
        // The status page gets a bare route of its own, for the same two reasons `/log` below
        // has one. `ui/dist` owns `/`, so with the front end installed the only address left
        // for this page is a scanner's mount — and a mount is exactly what the last scanner
        // takes with it: measured on the box, a box serving nothing answers 404 at `/eSCL`,
        // which is the state a person most needs the page for. Nothing shadows it either: no
        // file named `status` is in the built bundle, and no scanner is mounted there.
        if path == "/status" {
            return match request.method {
                Method::Get | Method::Head => self.page(request, lang, Kind::Index),
                _ => Response::status_only(405),
            };
        }
        // The log is a bare top-level route, which is the same choice `/api/v1` makes above: a
        // base path moves the front end and the scanner mounts, not the daemon's own pages. It
        // has to be matched here rather than left to the client fallback at the bottom, because
        // a file named `log` inside an installed `ui/dist` would otherwise answer it. No device
        // can shadow it either — `Scanner::path` is `/eSCL` or a 36-character uuid.
        if path == "/log" {
            return match request.method {
                Method::Get | Method::Head => self.page(request, lang, Kind::Log),
                _ => Response::status_only(405),
            };
        }
        // The longest prefix wins, so a second scanner under /<uuid> is not
        // swallowed by the first one's /eSCL.
        for scanner in &serving.scanners {
            let prefix = scanner.path();
            if path == prefix || path.strip_prefix(&prefix).is_some_and(|rest| rest.starts_with('/'))
            {
                return self.route(
                    scanner,
                    request,
                    path[prefix.len()..].trim_start_matches('/'),
                    lang,
                );
            }
        }
        // Whatever is left is either a file the front end was built with or nothing.
        if let Some(client) = self.client.as_ref() {
            if matches!(request.method, Method::Get | Method::Head) {
                if let Some(response) = client.get(path) {
                    return response;
                }
            }
        }
        Response::not_found(request)
    }

    /// Upstream compares against `mBasePath + "/"`, so a request line with an
    /// empty target is *not* the index page — it is one of the bare 404s.
    fn is_index(&self, path: &str) -> bool {
        let base = &self.blueprint.base_path;
        if base.is_empty() {
            path == "/"
        } else {
            path == *base || path == format!("{base}/") || path == format!("/{base}/")
        }
    }

    fn route(&self, scanner: &Arc<Scanner>, request: &Request, tail: &str, lang: Lang) -> Response {
        match (request.method, tail) {
            (Method::Get, "") | (Method::Get, "/") => self.page(request, lang, Kind::Index),
            (Method::Get, "ScannerCapabilities") => Response::xml(scanner.capabilities_xml()),
            (Method::Get, "ScannerStatus") => {
                let device = scanner.device_name();
                let state = self.jobs.state(device);
                Response::xml(scanner.status_xml(state, &self.jobs.status(device, &scanner.path())))
            }
            (Method::Get, "ScannerIcon") => match scanner.icon() {
                Some(png) => Response::ok("image/png", png.to_vec()),
                None => Response::not_found(request),
            },
            // A ticket becomes a job, and a job becomes the child that holds the
            // device. The scan itself waits for the first `NextDocument`.
            (Method::Post, "ScanJobs") => {
                // A name the backend has stopped reporting is not a device that is
                // busy. Taking a ticket on it costs the client a 503 at the first page
                // instead of at the ticket, which is the difference between a phone that
                // shows an error and one that spins.
                if self.is_stale(scanner.device_name()) {
                    self.log(
                        scanner,
                        "is not the device the backend reports any more; re-detecting",
                    );
                    return Response::status_only(503);
                }
                match self
                    .jobs
                    .take(scanner, job::settings(&request.body), request.header("accept"))
                {
                    Ok(job) => Response::created(&job.uri(&scanner.path())),
                    Err(e) => {
                        // The words go to the journal, not to the driver: an eSCL
                        // client has nowhere to put a message, which is why the status
                        // is the whole answer here.
                        self.refused(scanner, &e);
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
                    return Response::not_found(request);
                };
                match (request.method, action) {
                    (Method::Get, Some("NextDocument")) => match job.next_document() {
                        Ok(response) => response,
                        Err(e) => {
                            // A page that failed because the device left is the same
                            // news as a ticket refused for the same reason: the name
                            // being served is not the one the backend has.
                            let lost = job.lost();
                            if lost {
                                self.note_stale(scanner.device_name());
                            }
                            // Upstream answers this with a status and no body, and a
                            // body is not something an eSCL client reads, so the
                            // reason goes where a person does look: the journal.
                            let redetect = lost.then(|| self.redetect(lang));
                            self.log(
                                scanner,
                                &why_not_delivered(&e, &job.detail(), redetect, lang),
                            );
                            Response::status_only(e.status())
                        }
                    },
                    (Method::Delete, None) => {
                        job.cancel();
                        self.jobs.remove(id);
                        Response::status_only(200)
                    }
                    _ => Response::not_found(request),
                }
            }
            _ => Response::not_found(request),
        }
    }

    /// The pages the daemon writes for itself: what is on the box, what it says about itself,
    /// and — for `Kind::Log` — the lines it kept.
    ///
    /// A `?theme=` on the way in is a command rather than a preference, so it is answered with
    /// the cookie and a redirect back to the page without it. Everything else is drawn.
    ///
    /// Both kinds answer without logging: a page that writes a line because somebody read the
    /// lines would refill the buffer it is showing, and the newest entry would be the reading.
    fn page(&self, request: &Request, lang: Lang, kind: Kind) -> Response {
        let (theme, cookie) = status::decide(request);
        if let Some(cookie) = cookie {
            let mut response = Response::status_only(302);
            response.location = Some(status::retarget(&request.uri));
            return response
                .with_header("Cache-Control", "no-store")
                .with_header("Set-Cookie", cookie);
        }
        let client = self
            .client
            .as_ref()
            .map(|client| client.dir().display().to_string());
        let facts = self.facts(request, lang, client.as_deref());
        match kind {
            Kind::Index => Response::html(status::overview(
                &self.links(),
                client.as_deref(),
                lang,
                theme,
                &airsane_log::tail(status::ON_PAGE),
                &facts,
            )),
            // `tail` and `state` are two locks, so the count on the page can be one line
            // younger than the lines beside it. A buffer this size is being rewritten on the
            // same millisecond by definition; no second lock would make the pair atomic, and
            // a snapshot would mean holding one across the render.
            Kind::Log => {
                let wanted = status::wanted(request);
                Response::html(status::log(
                    lang,
                    theme,
                    &airsane_log::tail(wanted),
                    wanted,
                    &facts,
                ))
            }
        }
    }

    /// What this process knows about itself, assembled here so `status.rs` never has to reach
    /// for a `Server`.
    ///
    /// Every value comes from the same call the JSON routes make — `api::system`, `api::context`
    /// — because a status page and `/api/v1/system` that disagree would be two daemons, and only
    /// one of them can be the one a person believes.
    fn facts(&self, request: &Request, lang: Lang, client: Option<&str>) -> status::Facts {
        let base = if self.blueprint.base_path.is_empty() {
            "/"
        } else {
            &self.blueprint.base_path
        };
        let unlimited = lang.t("status.unlimited");
        let mut rows = vec![
            (
                "status.fact.version",
                format!("airsand {}", env!("CARGO_PKG_VERSION")),
            ),
            (
                "status.fact.listen",
                format!(":{} under {}", self.blueprint.port, base),
            ),
            ("status.fact.peer", crate::api::who(request)),
            ("status.devices", self.scanners().len().to_string()),
            ("status.fact.jobs", self.jobs.open().to_string()),
            ("status.fact.front_end", client.unwrap_or(crate::UI_DIR).to_string()),
        ];
        // A box with no spool has no numbers to print, and `diagnostics` says so below; the two
        // answers have to be the same one, so neither row appears rather than a confident zero.
        if let Some(spool) = self.spool() {
            let (files, bytes) = spool.usage();
            rows.push((
                "status.fact.spool",
                format!("{files} · {}", crate::spool::size_string(bytes)),
            ));
            let keep = spool.retention();
            // `0` is no limit on both of these clocks, which is what `Keep`'s own fields say.
            let size = if keep.max_bytes == 0 {
                unlimited.clone()
            } else {
                crate::spool::size_string(keep.max_bytes)
            };
            let age = if keep.max_age.is_zero() {
                unlimited.clone()
            } else {
                format!("{} d", keep.max_age.as_secs() / 86_400)
            };
            rows.push(("status.fact.keep", format!("{size} / {age}")));
        }
        if let Some(kib) = crate::api::freemem_kib() {
            rows.push(("status.fact.memory", format!("{kib} kB")));
        }
        rows.push((
            "status.fact.system",
            format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        ));
        let up = airsane_log::uptime();
        rows.push((
            "status.fact.uptime",
            if up.as_secs() < 3600 {
                format!("{} min {} s", up.as_secs() / 60, up.as_secs() % 60)
            } else {
                format!("{} h {} min", up.as_secs() / 3600, up.as_secs() / 60 % 60)
            },
        ));
        // The wall clock, from the same ring that started counting: a list of lines is only
        // worth reading if a person can tell whether it is younger than the fault they saw.
        let zone = crate::spool::offset();
        rows.push((
            "status.fact.since",
            crate::spool::wall(&airsane_log::started_at(), zone),
        ));
        let state = airsane_log::state();
        status::Facts {
            rows,
            checks: probe_messages(self),
            held: state.held,
            dropped: state.dropped,
        }
    }

    /// One entry per served scanner: what it is, where it is mounted, and whether it is
    /// scanning right now.
    fn links(&self) -> Vec<Entry> {
        let mut links: Vec<Entry> = self
            .snapshot()
            .scanners
            .iter()
            .map(|s| Entry {
                make_and_model: s.make_and_model().to_string(),
                device_name: s.device_name().to_string(),
                path: s.path(),
                state: self.jobs.state(s.device_name()).to_string(),
            })
            .collect();
        // Two scanners of one model would otherwise print the same word twice with no
        // way to tell which was which, so the second reads ` (2)` — the suffix
        // `announce` gives the record for the same reason.
        for at in 1..links.len() {
            let base = links[at].make_and_model.clone();
            if !links[..at]
                .iter()
                .any(|link| link.make_and_model == base)
            {
                continue;
            }
            let mut n = 2;
            while links[..at]
                .iter()
                .any(|link| link.make_and_model == format!("{base} ({n})"))
            {
                n += 1;
            }
            links[at].make_and_model = format!("{base} ({n})");
        }
        links
    }

    fn log(&self, scanner: &Scanner, why: &str) {
        logln!("{}: {why}", scanner.device_name());
    }
}

/// Which of the daemon's own pages a request is for. Both decide a colour scheme the same way
/// and both say the same facts; what differs is how many lines they print.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Kind {
    Index,
    Log,
}

/// The four checks `/api/v1/context` runs, taken out of the JSON so the page prints the very
/// strings the API does. Reaching for `diagnostics` rather than writing a second list of the
/// same four paths is the whole point: they cannot drift.
fn probe_messages(server: &Server) -> Vec<(bool, String)> {
    crate::api::diagnostics(server)
        .as_array()
        .map(|probes| {
            probes
                .iter()
                .filter_map(|probe| {
                    let message = probe.get("message")?.as_str()?.to_string();
                    Some((probe.get("success")?.as_bool()?, message))
                })
                .collect()
        })
        .unwrap_or_default()
}

/// What to say about a page that did not arrive: the action, then the backend's own
/// words when it has any. The status code is for the client, this is for the person
/// standing at the printer.
///
/// `lost` is the re-detection clause for a device that stopped answering as this name, or
/// `None` when the device is still the one the backend reports. The two refusals have
/// opposite remedies, and only the second has any business mentioning the power switch: a
/// sentence that mentions it for the first sends somebody to the one thing that is not
/// broken.
fn why_not_delivered(
    e: &crate::scan::Refused,
    detail: &str,
    lost: Option<String>,
    lang: Lang,
) -> String {
    let why = match e {
        crate::scan::Refused::Gone => lang.t("msg.no_page"),
        crate::scan::Refused::Conflict => lang.t("msg.no_sheet"),
        crate::scan::Refused::Unavailable => lang.t("msg.still_working"),
        crate::scan::Refused::Fault => match lost {
            Some(redetect) => lang.say("msg.stopped_answering", &[("redetect", &redetect)]),
            None => lang.t("msg.refused"),
        },
    };
    if detail.is_empty() || matches!(e, crate::scan::Refused::Unavailable) {
        // Nothing failed to explain the first: `Unavailable` means a page is on its
        // way, and the job has no error on it — the sentence is the whole answer.
        why
    } else {
        format!("{why} ({detail})")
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
            client_dir: None,
            spool: None,
            keep: crate::spool::Keep::default(),
            ocr: None,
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
        // A gate that says nothing about addresses is taken to mean the same thing whatever
        // the kernel does, which is the watcher's whole reason for asking rather than knowing.
        assert!(
            !gated.gate_follows_addresses(),
            "a gate that never mentions the box's own networks is nobody's to wake for"
        );
        assert!(
            !open.gate_follows_addresses(),
            "a server with no gate answers everybody and reloads for nothing"
        );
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
        let kinds: Vec<String> = server
            .services()
            .iter()
            .map(|s| s.txt["ty"].clone())
            .collect();
        assert_eq!(kinds, ["EPSON L3210 Series", "EPSON L3210 Series"]);
    }

    /// `epsonscan2` puts the USB bus and device numbers in the name it reports, and a
    /// replug moves them: the printer that left as `003:002` returns as `003:004`. That
    /// is the whole of what the daemon has to notice, and the reason the identity a
    /// client saved is deliberately not derived from it.
    fn replugged(model: Model) -> Model {
        let mut moved = model.clone();
        moved.info.name = moved.info.name.replace(":003:002:", ":003:004:");
        moved
    }

    #[test]
    fn a_scanner_that_comes_back_keeps_the_url_and_uuid_a_client_saved() {
        let (server, _) = Server::new(&config(""), vec![fixture::l3210()]);
        let before = server.scanners();
        let uri = before[0].uri().to_string();
        let uuid = before[0].uuid();
        let stable = before[0].stable_name().to_string();
        let announced = server.services();

        let swap = server.swap(vec![replugged(fixture::l3210())]);
        let after = server.scanners();
        assert_ne!(
            after[0].device_name(),
            before[0].device_name(),
            "the test needs a name that actually moved"
        );
        assert_eq!(after[0].uri(), uri);
        assert_eq!(after[0].uuid(), uuid);
        assert_eq!(after[0].stable_name(), stable);
        // So discovery has nothing to say: the record it holds is the record it wants,
        // and a phone that already added this scanner is not told about a new one.
        assert!(swap.publish.is_empty(), "{:?}", server.services());
        assert!(swap.withdraw.is_empty());
        // What *is* let go is the old name, which is now a device nothing can open. A
        // ticket kept on it would be answered by the dead handle it was taken with.
        assert_eq!(swap.released, vec![before[0].device_name().to_string()]);
        assert_eq!(server.services().len(), announced.len());
    }

    #[test]
    fn a_scanner_that_does_not_come_back_is_withdrawn() {
        let (server, _) = Server::new(&config(""), vec![fixture::l3210()]);
        let device = server.scanners()[0].device_name().to_string();
        let swap = server.swap(Vec::new());
        assert!(server.scanners().is_empty());
        assert_eq!(swap.withdraw, vec!["EPSON L3210 Series".to_string()]);
        assert!(swap.publish.is_empty());
        assert_eq!(swap.released, vec![device]);
        // The page a client had open is gone, so it is a 404 rather than a scanner that
        // answers with nothing.
        let response = server.handle(&get("/eSCL/ScannerCapabilities"));
        assert_eq!(response.status, 404);
    }

    #[test]
    fn a_scanner_that_appears_is_published() {
        let (server, _) = Server::new(&config(""), Vec::new());
        assert!(server.services().is_empty());
        let swap = server.swap(vec![fixture::l3210()]);
        assert_eq!(swap.publish.len(), 1);
        assert_eq!(swap.publish[0].instance, "EPSON L3210 Series");
        assert!(swap.withdraw.is_empty());
        assert!(swap.released.is_empty());
        assert_eq!(server.handle(&get("/eSCL/ScannerCapabilities")).status, 200);
    }

    /// A device the backend no longer reports is a name, not a lock: nothing is wrong
    /// with the scanner and no client is holding it, so the answer that helps is the one
    /// that says the list is being read again. Accepting the ticket instead costs the
    /// client a 503 at the first page, which is what a phone retries until the user gives
    /// up on the whole device.
    #[test]
    fn a_refused_name_gets_no_ticket_and_wakes_the_watcher() {
        let server = server();
        // A quarantine is only offered when there is somebody to lift it.
        server.set_watching();
        let device = server.scanners()[0].device_name().to_string();
        assert!(!server.is_stale(&device));
        server.note_stale(&device);
        assert!(server.is_stale(&device));
        let response = server.handle(&post("/eSCL/ScanJobs", "<ScanSettings></ScanSettings>"));
        assert_eq!(response.status, 503);
        assert_eq!(server.jobs.state(&device), "Idle");
        // The refusal is also the reason to go and ask, without waiting for a tick.
        assert!(server.probe_now.swap(false, Ordering::SeqCst));
        // A second refusal of the same name wakes the watcher again — it has no way to
        // know the first wake-up was not lost — but it is not a second entry in the
        // list of names to refuse.
        server.note_stale(&device);
        assert!(server.probe_now.load(Ordering::SeqCst));
        assert_eq!(server.stale.lock().unwrap().len(), 1);
        // A look at the backend is what lifts it, whatever it concludes.
        server.swap(vec![fixture::l3210()]);
        assert!(!server.is_stale(&device));
    }

    /// The half of that which the watcher can get wrong on its own: a name is quarantined
    /// because the backend was said not to report it, and the next look finds it there —
    /// the same list, in the same order. If "nothing changed" ends the look, the refusal
    /// outlives the evidence against it and the scanner answers 503 until somebody
    /// restarts the daemon, which is the symptom this flag was meant to avoid. So the flag
    /// has to be readable from outside, and a swap that re-describes the same device has
    /// to clear it.
    #[test]
    fn a_list_that_did_not_move_is_still_the_answer_a_quarantine_was_waiting_for() {
        let server = server();
        server.set_watching();
        let device = server.scanners()[0].device_name().to_string();
        assert!(!server.has_stale());
        server.note_stale(&device);
        assert!(
            server.has_stale(),
            "the watcher asks this before it skips a look"
        );
        assert_eq!(
            server.handle(&post("/eSCL/ScanJobs", "<ScanSettings></ScanSettings>")).status,
            503
        );
        // Nothing about the scanner moved, so this is the re-description a reload asks for
        // — and it is the look that settles it, because the name it keeps is the name that
        // was just refused. Whether the ticket then reaches the device is the device's
        // answer, not the gate's; the box run is what reads that part.
        server.revise();
        assert!(
            !server.has_stale(),
            "the refusal outlived the look that disproved it"
        );
        assert!(!server.is_stale(&device));
    }

    /// The other half of the honesty: `--hotplug=false` means nothing is going to look
    /// again, so a refusal must not promise that it is, and a name must not be
    /// quarantined into a 503 that only a restart clears.
    #[test]
    fn a_refusal_promises_nothing_the_daemon_cannot_do() {
        let server = server();
        let why = why_not_delivered(
            &crate::scan::Refused::Fault,
            "SANE error 9",
            Some(server.redetect(Lang::En)),
            Lang::En,
        );
        assert!(!why.contains("Re-detecting"), "{why}");
        assert!(why.contains("--hotplug=false"), "{why}");
        server.note_stale("epsonscan2:L3210 Series:003:002");
        assert!(server.probe_now.load(Ordering::SeqCst), "asked all the same");
        assert!(!server.is_stale("epsonscan2:L3210 Series:003:002"));
        // With a watcher, the same refusal is a quarantine.
        server.set_watching();
        server.note_stale("epsonscan2:L3210 Series:003:002");
        assert!(server.is_stale("epsonscan2:L3210 Series:003:002"));
    }

    /// The reload and the exit are different answers, and both happen on the socket the
    /// clients are already on: a `SIGHUP` that rebound the port would be the same
    /// teardown the C++ daemon dies during.
    #[test]
    fn a_reload_and_an_exit_are_answered_on_the_callers_socket() {
        let server = Arc::new(server());
        let listener = bind(0).expect("a socket to serve on");
        let port = listener.local_addr().expect("a bound port").port();
        server.request_reload();
        assert_eq!(server.serve(&listener).expect("serve"), Stop::Reload);
        // The reload was a return, not a rebind: the socket is where it was, still
        // listening, so a client that connects one millisecond later meets a scanner
        // rather than a refused port.
        assert_eq!(listener.local_addr().expect("still bound").port(), port);
        assert_eq!(
            listener.accept().err().map(|e| e.kind()),
            Some(WouldBlock),
            "the listener is alive and empty"
        );
        server.request_stop();
        assert_eq!(server.serve(&listener).expect("serve again"), Stop::Exit);
    }

    fn get(uri: &str) -> Request {
        Request {
            method: Method::Get,
            uri: uri.into(),
            version: (1, 1),
            headers: Vec::new(),
            body: Vec::new(),
            peer: None,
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

    /// A refused ticket is the message an eSCL client can never show: it gets a status code and
    /// no words, which is why the sentence was always written twice — once for the journal, once
    /// for the front end's notification. Now the journal copy has a reader on a phone, and this is
    /// the whole reason the ring exists: no paper, no child, no scanner in the room.
    #[test]
    fn a_refusal_survives_the_client_that_cannot_show_it() {
        let _turn = turn();
        let server = server();
        let scanner = &server.scanners()[0];
        let device = scanner.device_name().to_string();
        let said = server.refused(scanner, &crate::scan::Start::Unsupported("image/heif".into()));
        assert!(said.contains("image/heif"), "{said}");
        let kept = airsane_log::tail(airsane_log::LINES)
            .into_iter()
            .find(|line| line.text.contains(&device) && line.text.contains("cannot deliver"))
            .expect("the refusal wrote its own line");
        assert!(
            kept.text
                .starts_with(&format!("{}{device}: ", airsane_log::PREFIX)),
            "{}",
            kept.text
        );

        // The page prints the sentence a client could not, device name and all.
        let html = page_html(&server, "/log");
        assert!(html.contains("cannot deliver image/heif"), "{html}");
        assert!(html.contains(&device), "and it says which scanner: {html}");
    }

    /// The buffer is one per process, so a test that reads it cannot tell its own lines from the
    /// ones another test wrote while it rendered. The three that assert on content take a turn on
    /// this lock; the ones that merely render a page do not need one.
    fn turn() -> std::sync::MutexGuard<'static, ()> {
        static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
        LOCK.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The log is a page of the daemon's own, so it inherits the whole contract that comes with
    /// that: `no-store`, the theme cookie, the gate that already ran on the address. It answers
    /// with the lines this process actually wrote, which on a box reached from a phone is the
    /// only way anybody gets to read them.
    #[test]
    fn the_log_is_a_page_of_its_own() {
        let _turn = turn();
        let server = server();
        let marker = format!("the log route test {}", std::process::id());
        airsane_log::record(&format!("airsand: {marker}"));
        let mut response = server.handle(&get("/log"));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
        assert!(
            response
                .extra
                .iter()
                .any(|(name, value)| name == "cache-control" && value == "no-store"),
            "a page of lines nobody reads twice must not be cached: {:?}",
            response.extra
        );
        let html = String::from_utf8(response.drain().expect("a page has a body")).unwrap();
        assert!(html.contains(&marker), "{html}");
        assert!(
            html.contains("href=\"/status\""),
            "and a way back that is not the scan page: {html}"
        );
        assert!(
            !html.contains("<script"),
            "the lines are escaped, so the page still has no script"
        );

        // A path is matched exactly, and only by the two verbs that ask for a document.
        assert_eq!(server.handle(&post("/log", "")).status, 405);
        assert_eq!(server.handle(&get("/LOG")).status, 404, "the route is case-sensitive");
        for uri in ["/log?lines=1", "/log?lines=0", "/log?lines=many", "/log?lines=99999", "/log?lang=zh-CN"] {
            assert_eq!(server.handle(&get(uri)).status, 200, "{uri} is a depth, not an error");
        }

        // The theme command works here too, and lands back on the page with its count kept —
        // `retarget` drops the command and nothing else, so a bookmark is still the same depth.
        let dark = server.handle(&get("/log?theme=dark"));
        assert_eq!(dark.status, 302);
        assert_eq!(dark.location.as_deref(), Some("/log"));
        assert!(
            written(&dark).expect("a click is a write").starts_with("airsand-theme=dark;"),
            "and it is recorded"
        );
        let kept = server.handle(&get("/log?lines=400&theme=dark"));
        assert_eq!(kept.location.as_deref(), Some("/log?lines=400"));
    }

    /// Eight lines on the page that answers "is it up", the rest one click away. The index is
    /// the page a person reaches first, and a fault long enough to fill the buffer should not
    /// push the device list off a phone screen — nor should the caps go unmentioned.
    #[test]
    fn the_index_prints_a_few_lines_and_links_the_rest() {
        let _turn = turn();
        let server = server();
        for n in 0..airsane_log::LINES + 12 {
            airsane_log::record(&format!("airsand: index filler {n}"));
        }
        assert_eq!(
            printed(&page_html(&server, "/")),
            status::ON_PAGE,
            "the index shows its own budget, not the buffer's"
        );
        assert_eq!(printed(&page_html(&server, "/log?lines=64")), 64);
        assert_eq!(printed(&page_html(&server, "/log?lines=99999")), airsane_log::LINES);
        assert!(
            page_html(&server, "/log").contains("no longer fit"),
            "a ring that overflowed says so"
        );
    }

    /// Reading the ring is not writing to it. The render path only calls `tail` and `state`, and
    /// nothing here logs a request at all — `--access-log` is still refused at start-up — so a
    /// page a person reloads ten times a second costs the buffer nothing and cannot push the
    /// line they came for off the end.
    #[test]
    fn reading_the_log_leaves_no_trace_of_itself() {
        let _turn = turn();
        let server = server();
        let marker = format!("quiet while read {}", std::process::id());
        airsane_log::record(&format!("airsand: {marker}"));
        for uri in ["/log", "/log?lines=32", "/"] {
            let html = page_html(&server, uri);
            assert!(html.contains(&marker), "{uri} reads the same buffer: {html}");
        }
        for line in airsane_log::tail(airsane_log::LINES) {
            assert!(
                !line.text.contains("GET ") && !line.text.contains("/log?"),
                "a page view wrote a line about itself: {}",
                line.text
            );
        }
    }

    fn page_html(server: &Server, uri: &str) -> String {
        let mut response = server.handle(&get(uri));
        assert_eq!(response.status, 200, "{uri}");
        String::from_utf8(response.drain().expect("a page has a body")).unwrap()
    }

    /// Every same-origin link a page prints, in the order it prints them.
    fn hrefs(html: &str) -> Vec<String> {
        html.split("href=\"")
            .skip(1)
            .map(|rest| rest.split('"').next().unwrap_or("").to_string())
            .filter(|href| href.starts_with('/'))
            .collect()
    }

    /// A directory of the shape `ui/dist` has, written where the OS will let us, so the tests can
    /// be run against a box that owns its root the way the shipped box does.
    fn front_end() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "airsand-status-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("index.html"), b"<div id=app></div>").unwrap();
        dir
    }

    /// The box as it ships: the front end owns `/`, so the status page needs an address of the
    /// daemon's own, and the log page's "Back to status" has to mean that address rather than the
    /// root. `#110` was the link; the hole behind it is that a box whose mounts are gone had no
    /// status page at all, because the only way in was through a scanner.
    #[test]
    fn the_status_page_survives_the_front_end_taking_the_root() {
        let dir = front_end();
        let mut conf = config("");
        conf.client_dir = Some(dir.clone());
        let server = Server::new(&conf, vec![fixture::l3210()]).0;

        let app = page_html(&server, "/");
        assert_eq!(app, "<div id=app></div>", "the root stays the front end's");

        let status = page_html(&server, "/status");
        assert!(
            status.contains("EPSON L3210 Series") && status.contains("href=\"/log\""),
            "the daemon's page, with the log one click away: {status}"
        );
        let log = page_html(&server, "/log");
        assert!(
            log.contains("href=\"/status\"") && !log.contains("href=\"/\">"),
            "the way back is the status page, not the scan page: {log}"
        );
        for uri in ["/status", "/log"] {
            for href in hrefs(&page_html(&server, uri)) {
                assert_eq!(
                    server.handle(&get(&href)).status,
                    200,
                    "{href} was a dead link in {uri}"
                );
            }
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    /// No scanner served means no mount, and the page a person wants then is the one that says
    /// what is missing. `--client-dir` installed, the mount was the only address the status page
    /// had: measured on the box, `/eSCL` answers 404 with nothing served, and `/` answers the
    /// front end's empty list.
    #[test]
    fn the_status_page_answers_when_no_mount_is_left() {
        let server = Server::new(&config(""), Vec::new()).0;
        assert_eq!(
            server.handle(&get("/eSCL")).status,
            404,
            "the mount went with the device"
        );
        let mut response = server.handle(&get("/status"));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
        assert_eq!(server.handle(&post("/status", "")).status, 405);
        let html = String::from_utf8(response.drain().expect("a page has a body")).unwrap();
        assert!(
            html.contains("No scanner is connected"),
            "it says so rather than showing nothing: {html}"
        );
    }

    /// The lines a page printed, counted on the newlines this renderer puts between them.
    fn printed(html: &str) -> usize {
        let Some(rest) = html.split("<pre class=\"log\">").nth(1) else {
            return 0;
        };
        let body = rest.split("</pre>").next().unwrap_or_default();
        body.split('\n').count()
    }

    /// The root belongs to the front end. With none installed — the case a box that never
    /// ran `ui.sh push` is in — the root is the status page, so "is it up" has an answer
    /// that does not depend on a build artifact being present.
    #[test]
    fn the_root_is_the_front_end_and_without_one_the_status_page() {
        let mut response = server().handle(&get("/"));
        assert_eq!(response.status, 200);
        assert_eq!(response.content_type.as_deref(), Some("text/html"));
        let html = String::from_utf8(response.drain().expect("the page is a body")).unwrap();
        assert!(!html.contains("<form"), "a status page, not a scan form: {html}");
        assert!(html.contains("EPSON L3210 Series"), "{html}");
        assert!(html.contains("No front end is installed"), "{html}");
        assert!(html.contains(crate::UI_DIR), "the page names the directory it looked at: {html}");
    }

    /// Two scanners, one status page listing both — and every link it prints has to
    /// answer. The page used to build them from the base path, which is only the first
    /// half of where a scanner lives, so on a daemon with no base path the index linked
    /// to `/ScannerCapabilities` and met its own 404. Measured on the box at 22:1x.
    #[test]
    fn the_status_page_lists_every_scanner_and_no_link_is_dead() {
        let (server, _) = Server::new(&config(""), vec![fixture::l3210(), fixture::l3210()]);
        assert_eq!(server.scanners().len(), 2);
        let mut response = server.handle(&get("/"));
        let html = String::from_utf8(response.drain().expect("the page is a body")).unwrap();
        let linked = hrefs(&html);
        assert!(!linked.is_empty(), "{html}");
        for href in &linked {
            assert_eq!(
                server.handle(&get(href)).status,
                200,
                "{href} was a dead link in {html}"
            );
        }
        assert!(linked.iter().any(|h| h.starts_with("/eSCL/")), "{linked:?}");
        assert!(
            linked.iter().any(|h| h.len() > "/eSCL/".len() && !h.starts_with("/eSCL/")),
            "the second scanner is reachable under its own uuid: {linked:?}"
        );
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
            version: (1, 1),
            headers: Vec::new(),
            body: body.as_bytes().to_vec(),
            peer: None,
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
            "<ScanSettings><pwg:DocumentFormat>image/heif</pwg:DocumentFormat></ScanSettings>",
        ));
        assert_eq!(response.status, 400);
        // A format the capabilities document names is accepted here and encoded per
        // page, which is what upstream does; only a name nobody ever asked for is
        // turned away at the door. TIFF joined the deliverable list with its encoder.
        for format in ["application/pdf", "image/tiff"] {
            let body = format!(
                "<ScanSettings><pwg:DocumentFormat>{format}\
                 </pwg:DocumentFormat></ScanSettings>"
            );
            let response = server.handle(&post("/eSCL/ScanJobs", &body));
            assert_ne!(response.status, 400, "{format} is advertised, so it is promised");
        }
    }

    /// The scan form is gone, so the scanner's own path takes GET only. A client that
    /// still posts a urlencoded body to it gets the same absent answer as any other
    /// unknown verb rather than a job it never asked for: the door for a ticket is
    /// `/eSCL/ScanJobs`, and one door is the point.
    #[test]
    fn a_post_at_the_scanner_path_is_not_a_ticket() {
        let server = server();
        let response = server.handle(&post(
            "/eSCL",
            "DocumentFormat=image%2Fjpeg&download=Scan+and+download",
        ));
        assert_eq!(response.status, 404);
        assert_eq!(server.jobs.state("epsonscan2:L3210 Series:003:002"), "Idle");
    }

    /// A device that is not there is answered with the backend's own refusal, and
    /// the daemon stays up. The refusal arrives with the ticket rather than a request
    /// later: a job asks its child for the option table before the device is handed
    /// over, because that request is the one that meets `sane_open`'s answer, and the
    /// patience the goodbye window is spent on has to be spent somewhere real.
    #[test]
    fn a_device_that_is_not_there_is_refused_without_taking_the_daemon_down() {
        let mut model = fixture::l3210();
        model.info.name = "nosuch:gone".into();
        let server = Server::new(&config(""), vec![model]).0;
        let response = server.handle(&post("/eSCL/ScanJobs", "<ScanSettings></ScanSettings>"));
        assert_eq!(response.status, 503);
        // Nothing was left behind to keep the scanner busy.
        assert_eq!(server.jobs.state("nosuch:gone"), "Idle");
        assert_eq!(server.jobs.status("nosuch:gone", "/eSCL").len(), 0);
    }

    /// A status code is what a client parses and a person cannot read, so the
    /// refusal carries the backend's words beside the sentence: a 503 on the page
    /// says nothing about an open that never came back, the reason does.
    #[test]
    fn a_refusal_says_what_the_backend_said() {
        let stuck = "no answer from the backend 30s after it was asked to open epsonscan2:L3210";
        let why = why_not_delivered(&crate::scan::Refused::Fault, stuck, None, Lang::En);
        assert!(why.contains(stuck), "{why}");
        assert!(why.contains("power"), "{why}");
        // A page on its way has no failure to name. Attaching the status the last
        // frame ended with would tell a waiting client that something broke.
        let busy = why_not_delivered(&crate::scan::Refused::Unavailable, "SANE error 7", None, Lang::En);
        assert!(!busy.contains('('), "{busy}");
        assert!(!busy.contains("error 7"), "{busy}");
    }

    /// The refusal this daemon exists to get right. A device that stopped answering as
    /// the name the page holds is being re-detected, and the person reading the sentence
    /// is the one who must not be sent to unplug a working printer — the advice that was
    /// there before blamed the scanner for a name the daemon had outlived.
    #[test]
    fn a_page_lost_with_the_device_names_the_remedy_that_is_running() {
        let watched = server();
        watched.set_watching();
        let why = why_not_delivered(
            &crate::scan::Refused::Fault,
            "SANE status (11): Invalid argument",
            Some(watched.redetect(Lang::En)), Lang::En,
        );
        assert!(!why.contains("power"), "{why}");
        assert!(!why.contains("reload"), "{why}");
        assert!(why.contains("Re-detecting"), "{why}");
        // The backend's words still belong on the page: an I/O error and an EINVAL are
        // different news even when both mean the handle is gone.
        assert!(why.contains("Invalid argument"), "{why}");
    }

    /// Every route upstream has asks for its own verb (`server.cpp:596-655`), so a
    /// `OPTIONS` — which no eSCL client sends — matches nothing and is answered as an
    /// absent path, with the page a person can read. Measured against the live daemon:
    /// `curl -X OPTIONS /eSCL/ScannerCapabilities` on :8090 is a 404 with an HTML body.
    #[test]
    fn a_verb_no_route_takes_is_answered_as_absent() {
        let server = server();
        for uri in ["/eSCL", "/eSCL/ScannerCapabilities", "/eSCL/ScannerStatus"] {
            let probe = Request::new(Method::Options, uri, Vec::new());
            let response = server.handle(&probe);
            assert_eq!(response.status, 404, "{uri}");
            assert_eq!(response.content_type.as_deref(), Some("text/html"), "{uri}");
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
            version: (1, 1),
            headers: Vec::new(),
            body: Vec::new(),
            peer: None,
        };
        assert_eq!(server.handle(&request).status, 200);
    }

    #[test]
    fn a_query_string_does_not_hide_a_scanner_endpoint() {
        let response = server().handle(&get("/eSCL/ScannerCapabilities?x=1"));
        assert_eq!(response.status, 200);
    }

    #[test]
    fn a_second_scanner_moves_out_from_under_the_compatible_path() {
        let (server, _) = Server::new(&config(""), vec![fixture::l3210(), fixture::stub()]);
        let paths: Vec<String> = server.scanners().iter().map(|s| s.path()).collect();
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

    /// The second scanner answers under a UUID nobody types, so the status page is the only
    /// place it is named. `Server::new` gives the twins distinct device names (`…:1`,
    /// `…:2`), which is what lets the page tell two identical models apart.
    #[test]
    fn a_two_scanner_page_links_its_sibling_and_back() {
        let (server, _) = Server::new(&config(""), vec![fixture::l3210(), fixture::l3210()]);
        let second = server.scanners()[1].uuid();
        let mut first = server.handle(&get("/eSCL"));
        let html = String::from_utf8(first.drain().expect("the page is a body")).unwrap();
        assert!(
            html.contains(&format!("href=\"/{second}/ScannerCapabilities\"")),
            "no link to the sibling: {html}"
        );
        // Both are L3210s, so the row would otherwise be two identical words with no
        // way to tell which device it goes to.
        assert!(
            html.contains("EPSON L3210 Series (2)</a>"),
            "the sibling is labelled like the record is: {html}"
        );
        assert!(
            html.contains(">EPSON L3210 Series</a>"),
            "the first keeps the plain name: {html}"
        );
        // Under its own path the page is the same page: there is no per-scanner form to
        // come back from, so the one list is what a person lands on either way. Up to the
        // activity block, at least — that block is the process-wide ring, and every other test
        // in this binary is writing into it between these two renders.
        let mut other = server.handle(&get(&format!("/{second}")));
        let back = String::from_utf8(other.drain().expect("the page is a body")).unwrap();
        let drawn = |html: &str| {
            html.split("<p class=\"logmeta\"")
                .next()
                .unwrap_or(html)
                .to_string()
        };
        assert_eq!(
            drawn(&back),
            drawn(&html),
            "one status page, whichever path it was asked from"
        );
        assert!(back.contains("href=\"/log\""), "from either one: {back}");
        assert_eq!(
            server.handle(&get(&format!("/{second}/ScannerStatus"))).status,
            200
        );
    }

    /// The language is decided per request and nowhere else: a daemon that answers the LAN
    /// with no database has nowhere to keep a session, and a language has no cookie to hide
    /// in. The status page's colour scheme is the one preference that does get a cookie,
    /// because there is no URL to carry it to a second time (`status.rs:decide`). The
    /// switcher's `?lang=` wins because it is a click, then the client's own
    /// `Accept-Language`, then English. Only the pages are affected — the two documents are
    /// read by iOS and sane-airscan, which parse them literally.
    #[test]
    fn a_page_is_answered_in_the_language_the_client_asked_for() {
        let server = server();
        let body = |uri: &str, accept: Option<&str>| {
            let mut request = get(uri);
            if let Some(accept) = accept {
                request
                    .headers
                    .push(("accept-language".into(), accept.into()));
            }
            let mut response = server.handle(&request);
            String::from_utf8(response.drain().expect("the page is a body")).unwrap()
        };
        assert!(body("/eSCL", None).contains("Connected scanners"), "no news is English");
        assert!(
            body("/eSCL?lang=zh-CN", None).contains("已连接的扫描仪"),
            "the switcher's own tag has to be readable back"
        );
        assert!(
            body("/eSCL", Some("zh-CN,zh;q=0.9,en;q=0.8")).contains("已连接的扫描仪"),
            "a phone that never clicked still gets its language"
        );
        assert!(
            body("/eSCL?lang=en", Some("zh-CN")).contains("Connected scanners"),
            "a click on the way back must not be overruled by the header"
        );
        // The document element carries the choice, and so does the switcher: with no cookie
        // and no session, the only thing that can carry a language across a click is the URL.
        let zh = body("/eSCL?lang=zh-CN", None);
        assert!(zh.contains("<html lang=\"zh-CN\">"), "{zh}");
        assert!(zh.contains("href=\"?lang=en\""), "the switcher offers the other one: {zh}");
        // And the documents are one document whatever the browser claims: byte for byte,
        // because iOS and sane-airscan parse them and have no vocabulary for a translated
        // element.
        assert_eq!(
            body("/eSCL/ScannerCapabilities", Some("zh-CN")),
            body("/eSCL/ScannerCapabilities", None)
        );
    }

    /// The corner's scheme links are plain `<a>`s, so the whole round trip is headers: the
    /// click answers with a cookie and a redirect that takes the command out of the address
    /// bar, and the next request — carrying that cookie back — is drawn in the pinned scheme
    /// with no media query left in it.
    #[test]
    fn a_scheme_click_is_recorded_in_a_cookie_and_the_page_follows_it() {
        let server = server();
        let asked = server.handle(&get("/eSCL?theme=dark"));
        assert_eq!(asked.status, 302);
        assert_eq!(
            asked.location.as_deref(),
            Some("/eSCL"),
            "a bookmarked `?theme=dark` would outrank every later click"
        );
        let cookie = written(&asked).expect("the click has to be written down");
        assert!(cookie.starts_with("airsand-theme=dark;"), "{cookie}");

        let mut held = get("/eSCL");
        held.headers.push(("cookie".into(), cookie));
        let mut page = server.handle(&held);
        assert_eq!(page.status, 200);
        let html = String::from_utf8(page.drain().expect("the page is a body")).unwrap();
        assert!(!html.contains("prefers-color-scheme"), "the browser is overruled: {html}");
        assert!(html.contains("background:#121212"), "{html}");
        assert!(
            html.contains("?lang=en&amp;theme=light"),
            "and the corner offers the way back: {html}"
        );

        // Going back to the browser's answer removes the cookie rather than relabelling it.
        let cleared = server.handle(&get("/?theme=auto"));
        assert_eq!(cleared.status, 302);
        let cleared = written(&cleared).expect("clearing is a write too");
        assert!(cleared.starts_with("airsand-theme=;"), "{cleared}");
        assert!(cleared.contains("Max-Age=0"), "{cleared}");

        // A protocol document is not a page: a command in its URL buys it nothing, and it
        // answers without a header of the sort.
        let document = server.handle(&get("/eSCL/ScannerCapabilities?theme=dark"));
        assert_eq!(document.status, 200);
        assert!(written(&document).is_none(), "iOS gets no cookie");
    }

    fn written(response: &Response) -> Option<String> {
        response
            .extra
            .iter()
            .find(|(name, _)| name == "set-cookie")
            .map(|(_, value)| value.clone())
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
        // The daemon's own pages stay where they are, like `/api/v1`: they describe the process,
        // not a device, and a client that is served under a prefix still reads the same log.
        assert_eq!(server.handle(&get("/log")).status, 200);
        assert_eq!(server.handle(&get("/airsane/log")).status, 404);
    }

    /// A model that could not be read is a name on a list, not a device that has left. The
    /// watcher decides *when* to ask again and this decides *whether anything is owed*, so the
    /// hand-off has to be readable and has to say which names it closed — a look that finds the
    /// model, and a look that finds the device gone, both take a name off the list, and only the
    /// first is a scanner the client can now use.
    #[test]
    fn a_model_owed_is_a_name_and_not_a_missing_device() {
        let server = server();
        let device = server.scanners()[0].device_name().to_string();
        assert!(!server.has_waiting(), "a read model owes nothing");

        let other = "epsonscan2:X:003:002:esci2:usb:ES9999:9999".to_string();
        assert_eq!(
            server.set_waiting(&[other.clone()]),
            Vec::<String>::new(),
            "nothing was owed, so nothing stopped being owed"
        );
        assert!(server.has_waiting());
        assert_eq!(server.waiting(), vec![other.clone()]);

        // The next look still cannot open it: the same list, and the name is not settled.
        assert!(server.set_waiting(&[other.clone()]).is_empty());
        assert_eq!(server.waiting(), vec![other.clone()]);

        // The look after that read it, and the list comes back empty with the name in the
        // settlement — which is what the daemon turns into its one line of relief.
        assert_eq!(server.set_waiting(&[]), vec![other]);
        assert!(!server.has_waiting());
        assert!(
            !server.is_stale(&device),
            "owing a model is not the same flag as being refused as gone"
        );
    }

    /// With no model there is no scanner and no record: nothing binds a name to an eSCL path,
    /// so `/eSCL/ScannerCapabilities` is a 404 and `services()` — which is the only thing
    /// `--mdns-announce` is given — is empty. This is what a box whose scanner is held, or
    /// switched off, publishes while it waits: a port and nothing else.
    #[test]
    fn a_server_with_nothing_described_advertises_nothing() {
        let server = Server::new(&config(""), Vec::new()).0;
        assert!(server.scanners().is_empty());
        assert!(
            server.services().is_empty(),
            "an empty device list must not become an empty announcement"
        );
        assert_eq!(server.handle(&get("/eSCL/ScannerCapabilities")).status, 404);
        // The administrative surface still answers, because the daemon is up and a person
        // needs to be able to see that it is.
        assert_eq!(
            server.handle(&get("/api/v1/context")).status,
            200,
            "the front end needs the empty device list, not a dead port"
        );

        // And the model arriving later is the whole recovery: one swap, and the scanner,
        // its URL space and its discovery record are there together. Nothing about this
        // needs the process to have started again, which is the point of #75.
        let swap = server.swap(vec![fixture::l3210()]);
        assert_eq!(server.scanners().len(), 1);
        assert_eq!(
            swap.publish.len(),
            1,
            "the record is published by the look that read the model, not before it"
        );
        assert!(swap.withdraw.is_empty());
        assert!(swap.released.is_empty());
        assert_eq!(server.handle(&get("/eSCL/ScannerCapabilities")).status, 200);
    }
}
