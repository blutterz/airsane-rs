//! airsand — AirSane-compatible eSCL/AirScan scanner daemon.
//!
//! M1 gave backend detection, device listing and the option model; M2 the eSCL
//! documents; M3/M4 the frames and their failure; M5 the discovery record. The
//! command line and all three of its files are here — `ignore.conf`, which decides
//! what is a scanner at all, `access.conf`, which decides who may ask, and
//! `options.conf`, which decides what each one is shown as and how its pixels are
//! corrected — so the daemon is started the same way as the C++ one.

use airsane_config::{
    cli, AccessFile, Defaults, Hostname, IgnoreList, LoadError, Options, OptionsFile,
};
use airsane_log::logln;
use airsane_sane::sys::SANE_STATUS_EOF;
use airsane_sane::{Constraint, Value};
use std::io::Write;
use std::net::IpAddr;
use std::sync::Arc;

/// `SIGHUP` and `SIGTERM`, turned into requests rather than deaths.
mod signals;

/// An address of this box appearing or going away, turned into the same request.
/// Started beside the signal watcher and for the same reason: the frozen `local on`
/// prefixes of `access.conf` are the one thing a route advertisement can break, and it
/// breaks them without anybody touching the daemon.
mod addresses;

/// The sweeps' own moments, so that an abandoned run is let go without a client asking for it.
mod settler;

/// A panic hook that keeps what the default one prints and adds a line to the ring, so a thread
/// that no client was waiting on does not die without a witness.
mod panics;

/// This build's own options, none of which the C++ daemon has. They are printed
/// after upstream's table — which `airsane-config`'s test keeps identical to
/// `airsaned --help` — because a person who finds them in `ps` is entitled to know
/// where they come from.
const OURS: &str = "\
this build's own options, none of which `airsaned' has:

  --list                  print detected scanners, the way `scanimage -L' does
  --dump-options=DEVICE   print every option the backend exposes for DEVICE
  --test-scan=DEVICE      open DEVICE, scan one small frame, report the read loop
  --mdns-dump             print the announcement each scanner would make and exit
  --icon=PATH             PNG to serve as ScannerIcon, overriding options.conf
  --client-dir=PATH       directory to serve the front end from (`ui/dist`, built
                          by scripts/ui.sh); without it the daemon looks for
                          /usr/local/share/airsane-ui, and with neither the
                          built-in page is `/`
  --spool=PATH            directory to keep finished scans in, for the front end's
                          Files page; without it the daemon uses
                          /var/lib/airsand/scans when that state directory exists,
                          and `--spool=` keeps nothing and writes no files
  --keep-days=N           a kept scan older than N days is dropped by the sweep
                          (default: 30; `0` never prunes by age, which is what a
                          directory holding somebody's archive needs)
  --keep-mb=N             the whole spool above N MB is pruned oldest first
                          (default: 512; `0` is no byte limit)
  --ocr=true|false        ask tesseract for a text layer after the file is delivered;
                          on unless said otherwise, and off with no spool to read pages
                          from (default: true)
  --tesseract=PATH        the engine to ask (default: /usr/bin/tesseract)
  --ocr-language=LANGS    tesseract's language list, e.g. `chi_sim+eng` or `eng`
                          (default: chi_sim+eng)

  --sane-child=DEVICE     internal: hold DEVICE for the daemon, on stdin and stdout
  --sane-probe=SCOPE      internal: answer what the backend is and reports, on stdout

On Linux, while the C++ daemon is in service, two defaults above differ from
this build's: it listens on 8091 and it does not announce. macOS uses the
standalone defaults (port 8090 and announcements enabled). `--unix-socket=` is
refused at startup rather than answered with a TCP listener.
";

/// The flags taken off the line before the config reader sees it: what to do
/// instead of serving, and how the daemon asks a child to hold a device. Neither is
/// part of the interface the other daemon has, so neither belongs in its parser.
#[derive(Debug, Default)]
struct Own {
    list: bool,
    dump_options: Option<String>,
    test_scan: Option<String>,
    sane_child: Option<String>,
    sane_probe: Option<String>,
    mdns_dump: bool,
    icon: Option<String>,
    client_dir: Option<String>,
    spool: Option<String>,
    /// `None` is the default: OCR on, because the engine is a child and a box without it says so
    /// per scan rather than at startup.
    ocr: Option<bool>,
    tesseract: Option<String>,
    ocr_language: Option<String>,
    /// The two retention rules, each `None` for "leave the default". `Some(0)` is not "keep
    /// nothing" — it switches that rule off, the way `spool::Keep` already reads a zero.
    keep_days: Option<u64>,
    keep_mb: Option<u64>,
}

impl Own {
    /// Split rather than parse. Everything that is not one of ours goes to
    /// [`cli::parse`], which is the thing that knows how to complain about an
    /// unknown option, and knows it in upstream's words.
    fn split(argv: &[String]) -> (Own, Vec<String>) {
        let mut own = Own::default();
        let mut rest = Vec::new();
        for arg in argv {
            let (name, value) = match arg.split_once('=') {
                Some((name, value)) => (name, Some(value)),
                None => (arg.as_str(), None),
            };
            match (name, value) {
                ("--list", None) => own.list = true,
                ("--mdns-dump", None) => own.mdns_dump = true,
                ("--dump-options", Some(v)) => own.dump_options = Some(v.to_string()),
                ("--test-scan", Some(v)) => own.test_scan = Some(v.to_string()),
                ("--sane-child", Some(v)) => own.sane_child = Some(v.to_string()),
                ("--sane-probe", Some(v)) => own.sane_probe = Some(v.to_string()),
                ("--icon", Some(v)) => own.icon = Some(v.to_string()),
                ("--client-dir", Some(v)) => own.client_dir = Some(v.to_string()),
                ("--spool", Some(v)) => own.spool = Some(v.to_string()),
                // A value that is not a number is left for the config reader, the same way
                // `--ocr=maybe` is: ours is the flag, not the complaint.
                ("--keep-days", Some(v)) if v.parse::<u64>().is_ok() => {
                    own.keep_days = v.parse().ok()
                }
                ("--keep-mb", Some(v)) if v.parse::<u64>().is_ok() => own.keep_mb = v.parse().ok(),
                ("--ocr", None) => own.ocr = Some(true),
                ("--ocr", Some(v)) => match v {
                    "true" | "1" | "yes" => own.ocr = Some(true),
                    "false" | "0" | "no" => own.ocr = Some(false),
                    // `--ocr=maybe` is nobody's option; the config parser says so in
                    // upstream's words.
                    _ => rest.push(arg.clone()),
                },
                ("--tesseract", Some(v)) => own.tesseract = Some(v.to_string()),
                ("--ocr-language", Some(v)) => own.ocr_language = Some(v.to_string()),
                // `--list=x` is nobody's option, and saying so is the parser's job.
                _ => rest.push(arg.clone()),
            }
        }
        (own, rest)
    }
}

/// `access.conf` in the shape a server can use: the line that decided is the reason,
/// and a peer the file says nothing about is refused by the file's own rule that an
/// unmatched address is not allowed.
struct Allowed(AccessFile);

impl airsane_escl::Gate for Allowed {
    fn refusal(&self, peer: IpAddr) -> Option<String> {
        (!self.0.is_allowed(peer)).then(|| match self.0.matched(peer) {
            Some(line) => format!("refused by access.conf: {line}"),
            None => "refused by access.conf: no rule covers this address".to_string(),
        })
    }

    /// A `local on` line is the file talking about this box, and only the file knows
    /// whether it did. The shipped rules have one, which is the case the address
    /// watcher exists for.
    fn responds_to_addresses(&self) -> bool {
        self.0.uses_local()
    }
}

fn main() {
    // First, before anything that can take a while: the status page prints how long this process
    // has been up, and that is its own age only if the clock is anchored here rather than when a
    // page is first read. Measured on the box before this line existed — a process the kernel
    // started at 18:15:51 printed "started at 18:16:15", because that was the first time anybody
    // opened the page.
    airsane_log::mark_start();
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (own, given) = Own::split(&argv);

    // A child is the one process here that has to stay killable by hand, and it would
    // inherit the mask below through `fork` and `exec`, so the mask is undone before the
    // branch that decides what this process is.
    signals::unblock();
    // Before anything that would load a backend: this process is about to become
    // the one that holds it, alone.
    if let Some(device) = own.sane_child {
        std::process::exit(sane_child(&device));
    }
    if let Some(scope) = own.sane_probe {
        std::process::exit(sane_probe(&scope));
    }
    // Before anything that can outlive this function: a thread started after this point
    // inherits the mask, and a thread started before it can be the one the kernel answers
    // a `SIGTERM` with — by killing, not by asking.
    signals::block();

    // Before any thread that could outlive this function is started: the hook is per-process, and
    // the threads worth witnessing — connections, re-detection, addresses, the sweeper, the OCR
    // queue — are all of them started below here.
    panics::watch();

    let defaults = runtime_defaults();
    let opts = match cli::parse(&given, defaults) {
        Ok(opts) => opts,
        Err(failure) => {
            // Upstream's split: the complaints on stderr, the table on stdout.
            for message in &failure.messages {
                logln!("{message}");
            }
            if failure.show_table {
                // Upstream's table verbatim, with upstream's numbers in it: the
                // `Defaults` above are what this build starts with beside the C++
                // daemon, and `--help` is where the two are told apart, not where
                // the table is rewritten. `airsane-config`'s test and
                // `scripts/compare-cli.sh` both hold this to `airsaned --help`.
                print!("{}", cli::table(&Defaults::UPSTREAM));
                if failure.is_help() {
                    print!("{OURS}");
                }
            }
            std::process::exit(if failure.is_help() { 0 } else { 2 });
        }
    };
    for warning in &opts.warnings {
        logln!("warning: {warning}");
    }
    not_yet(&opts);

    // A socket this daemon cannot bind is not something to fall back from. Asking
    // for a unix socket is asking not to be reachable over TCP, and answering that
    // with a TCP listener is the one mistake the operator did not make.
    if !opts.unix_socket.is_empty() {
        logln!(
            "--unix-socket={} is not supported; refusing to serve TCP \
             instead of it",
            opts.unix_socket
        );
        std::process::exit(1);
    }

    // Both files are the running daemon's, so both are read from the same paths and
    // a mistake in either is said the way that daemon would say it.
    let files = match read_files(&opts) {
        Ok(files) => files,
        Err(reason) => {
            logln!("{reason}");
            std::process::exit(1);
        }
    };

    // The one look at the backend, and it is through a child: a library that dies
    // on the way to answering must leave this process standing, because this is the
    // process that is answering the LAN.
    let airsane_sane::Probe {
        version,
        reason,
        devices,
    } = match airsane_sane::probe(opts.local_scanners_only) {
        Ok(probe) => probe,
        Err(e) => {
            logln!("could not ask the backend what it has: {e}");
            std::process::exit(1);
        }
    };
    let Some(backend) = &version else {
        logln!(
            "{}",
            reason.unwrap_or_else(|| "no SANE backend available".to_string())
        );
        std::process::exit(1);
    };

    let code = if own.list {
        // `scanimage -L` knows nothing of ignore.conf, and neither does this: the
        // list is what the backend has, not what the daemon will serve.
        list(backend, devices)
    } else if let Some(device) = &own.dump_options {
        dump_options(device)
    } else if let Some(device) = &own.test_scan {
        test_scan(device)
    } else {
        let devices = files.hide(devices);
        // The one key of the file this build cannot honour yet, named only where it
        // is actually asked for: a scanner whose gray mode is unusable is the reason
        // the key exists, and its operator needs to know the request still goes to
        // the backend as gray.
        for device in &devices {
            let asked = format!("{} {}", device.vendor, device.model);
            if files
                .options
                .for_scanner(&device.name, &asked)
                .synthesize_gray
            {
                logln!(
                    "warning: {}: synthesize-gray is not acted on; a gray \
                     scan asks this device for gray",
                    device.name
                );
            }
        }
        if own.mdns_dump {
            mdns_dump(&opts, &own, &files, devices)
        } else {
            serve(&opts, &own, &files, devices)
        }
    };
    std::process::exit(code);
}

fn runtime_defaults() -> Defaults {
    #[cfg(target_os = "macos")]
    {
        Defaults::UPSTREAM
    }
    #[cfg(not(target_os = "macos"))]
    {
        Defaults {
            listen_port: airsane_escl::SIDE_BY_SIDE_PORT,
            mdns_announce: false,
        }
    }
}

/// The three files, as one thing, because a reload reads all three and each one's
/// failure has a different answer.
struct Files {
    ignored: IgnoreList,
    access: AccessFile,
    options: OptionsFile,
}

impl Files {
    /// The devices this daemon will not pretend are its own. Said once per device, as
    /// upstream says it: the file exists to break the loop between two eSCL servers, and
    /// a device that quietly vanishes from the list is a mystery to whoever edited it.
    fn hide(&self, devices: Vec<airsane_sane::DeviceInfo>) -> Vec<airsane_sane::DeviceInfo> {
        devices
            .into_iter()
            .filter(|device| {
                let hidden = self.ignored.is_ignored(&device.name);
                if hidden {
                    logln!("{} is on the ignore list", device.name);
                }
                !hidden
            })
            .collect()
    }
}

/// Read them. `Err` is the one case this daemon refuses to start on: an
/// `access.conf` that cannot be used. Upstream exits on a line it cannot parse, and so
/// does this — a rule that was walked past is a door left open, and on a box with a
/// public IPv6 prefix that is not a mistake to run with.
///
/// The other two are warnings: `ignore.conf` missing means the other daemon's devices
/// may come back as ours, and `options.conf` missing means every scanner keeps its
/// backend defaults. Neither is a reason to have no scanner.
fn read_files(opts: &Options) -> Result<Files, String> {
    let ignored = match IgnoreList::load(&opts.ignore_list) {
        Ok(ignored) => ignored,
        Err(e) => {
            logln!(
                "warning: cannot read {}: {e}; nothing is hidden, so escl: \
                 and airscan: devices may be this box's own loop",
                opts.ignore_list.display()
            );
            IgnoreList::empty()
        }
    };
    for warning in ignored.warnings() {
        logln!("warning: {warning}");
    }
    let access = match AccessFile::load(&opts.access_file) {
        Ok(access) => access,
        Err(LoadError::Unusable(reason)) => {
            return Err(format!("{}: {reason}", opts.access_file.display()));
        }
        Err(LoadError::Io(e)) => {
            return Err(format!(
                "cannot read {}: {e}; starting without it would answer everybody",
                opts.access_file.display()
            ));
        }
    };
    if access.allows_everyone() {
        logln!(
            "{} says nothing about anybody; every address is served",
            opts.access_file.display()
        );
    }
    let options = match OptionsFile::load(&opts.options_file) {
        Ok(options) => options,
        Err(e) => {
            logln!(
                "warning: cannot read {}: {e}; every scanner keeps its \
                 backend defaults and the icon comes from --icon alone",
                opts.options_file.display()
            );
            OptionsFile::empty()
        }
    };
    for warning in options.warnings() {
        logln!("warning: {warning}");
    }
    Ok(Files {
        ignored,
        access,
        options,
    })
}

/// Read them again, for `SIGHUP`.
///
/// A file that has become unreadable is not a reason to forget what it said: the rules
/// in force were reviewed by somebody, and a typo made at eleven at night must not open
/// the door. So the caller keeps the previous `Files` and is told which one was kept.
fn reread(opts: &Options) -> Option<Files> {
    match read_files(opts) {
        Ok(files) => Some(files),
        Err(reason) => {
            logln!("{reason}; keeping the rules already in force");
            None
        }
    }
}

/// What this build does not act on yet, said only about the options somebody
/// typed. A silently ignored option is worse than an unsupported one: the operator
/// is left believing they have a rule.
fn not_yet(opts: &Options) {
    let asked = |name: &str| opts.given.iter().any(|given| given == name);
    let warn = |text: &str| logln!("warning: {text}");

    if !opts.interface.is_empty() {
        warn(format!(
            "--interface={} changes nothing: this daemon binds every address, and it \
             is access.conf's `local on' that decides who is answered",
            opts.interface
        )
        .as_str());
    }
    if !opts.access_log.is_empty() {
        warn("--access-log is not implemented; refusals and errors go to stderr, and the last \
              64 kB of them stay readable at /log on the port this daemon serves");
    }
    if asked("network-hotplug") {
        warn("--network-hotplug changes nothing here: the daemon binds every address the \
              box has, so one it gains or loses is served without being noticed, which is \
              the outcome that option asks for");
    }
    if asked("reload-delay") && !opts.hotplug {
        warn(format!(
            "--reload-delay={} waits between a device event and the re-detection it asks \
             for, and --hotplug=false means there is no event to wait for",
            opts.reload_delay
        )
        .as_str());
    }
    if asked("purge-interval") {
        warn("--purge-interval is not a timer here; a ticket nobody came back for is \
              reclaimed by the request that would have been told the scanner is busy");
    }
    if asked("persistent-sane-init") {
        warn("--persistent-sane-init describes a process that no longer holds SANE: \
              every device is opened by a child of its own");
    }
    if asked("reset-option") {
        warn("--reset-option gates a button the status page does not have; SIGHUP \
              reloads either way");
    }
    if asked("disclose-version") {
        warn("--disclose-version gates text the admin page does not write");
    }
    if asked("random-paths") {
        warn("--random-paths is not implemented; a scanner is at /eSCL, /scanner2, \
              /scanner3 in detection order");
    }
    if asked("compatible-path") {
        warn("--compatible-path is always on here: the first scanner is at /eSCL");
    }
}


/// `airsand --sane-probe=SCOPE`: this process is the one that may load the backend.
#[cfg(unix)]
fn sane_probe(scope: &str) -> i32 {
    airsane_sane::child_probe_main(scope != "all")
}

#[cfg(not(unix))]
fn sane_probe(_scope: &str) -> i32 {
    eprintln!("airsand: probing the backend from another process needs a unix descriptor handoff");
    2
}

fn config(opts: &Options, own: &Own, files: &Files) -> airsane_escl::Config {
    let system = airsane_escl::hostname();
    // `%h` and `%H` are the name avahi-daemon publishes, which means asking it. Not
    // answering is the fallback upstream has too when the daemon is not running, and
    // it is said because the URLs a client gets back are the wrong host otherwise.
    let hostname = opts.hostname.resolve(&system, None);
    if matches!(opts.hostname, Hostname::Avahi { .. }) {
        logln!(
            "warning: the base url asked for avahi's name and avahi was not \
             asked; handing out {hostname}"
        );
    }
    airsane_escl::Config {
        port: opts.listen_port,
        base_path: opts.base_path.clone(),
        hostname,
        webinterface: opts.web_interface,
        icon: match &own.icon {
            Some(path) => match std::fs::read(path) {
                Ok(png) => Some(png),
                Err(e) => {
                    logln!("could not read {path}: {e}");
                    None
                }
            },
            None => None,
        },
        job_timeout: opts.job_timeout,
        mdns_secure: opts.announce_secure,
        options: files.options.clone(),
        gate: Some(Arc::new(Allowed(files.access.clone()))),
        client_dir: client_dir(own),
        spool: spool_dir(own),
        keep: keep_policy(own),
        ocr: ocr_settings(own),
    }
}

/// What the sweep is allowed to remove. The defaults (30 days, 512 MB) are right for a spool that
/// only ever holds what this daemon scanned: every file in it has a person who made it yesterday.
/// A directory that also carries an archive brought over from elsewhere does not — the age rule
/// reads mtime, so a scan from 2024 is a day old to nobody and eight years old to the sweep, and
/// the first pass after the copy would delete the thing that was just migrated. `--keep-days=0`
/// switches that rule off and leaves the byte budget, which is the one that actually protects the
/// box, doing the same job on size rather than on date.
fn keep_policy(own: &Own) -> airsane_escl::spool::Keep {
    let mut keep = airsane_escl::spool::Keep::default();
    if let Some(days) = own.keep_days {
        keep.max_age = std::time::Duration::from_secs(days * 86_400);
    }
    if let Some(mb) = own.keep_mb {
        keep.max_bytes = mb * 1024 * 1024;
    }
    keep
}

/// What the daemon was told about the OCR engine, or `None` for a daemon that does not offer it.
///
/// On by default: the cost of being wrong in that direction is one line in the journal and a Files
/// row that says the engine is missing, while the cost of the other is a pipeline nobody can find.
/// The server still refuses to start a worker without a spool, because the pages a child reads
/// have to be files.
fn ocr_settings(own: &Own) -> Option<airsane_escl::ocr::Settings> {
    if own.ocr == Some(false) {
        return None;
    }
    let mut settings = airsane_escl::ocr::Settings::default();
    if let Some(program) = &own.tesseract {
        settings.program = std::path::PathBuf::from(program);
    }
    if let Some(language) = &own.ocr_language {
        settings.language = language.clone();
    }
    Some(settings)
}

/// Where the front end is served from, when the line does not name it.
///
/// The unit gains no parameter for this, and that is the point: `scripts/ui.sh push`
/// installs to one path behind a symlink, so the daemon the unit has always started finds
/// the new front end by itself. A box that has never had it installed gets the built-in
/// page, which is what it had before the option existed.
fn client_dir(own: &Own) -> Option<std::path::PathBuf> {
    given(own.client_dir.as_deref(), airsane_escl::UI_DIR, true)
}

/// Where scans are kept, when the line does not name it.
///
/// The test is on the *state* directory rather than on the spool inside it, because
/// `StateDirectory=airsand` is what says this is the unit's box: systemd creates it before
/// `saned` runs, and this daemon creates the one directory under it. A daemon started by
/// hand on a machine that has never had the unit must not invent a `/var` tree — it answers
/// the files routes with 501 instead, which is what a box that keeps nothing does.
fn spool_dir(own: &Own) -> Option<std::path::PathBuf> {
    given(own.spool.as_deref(), airsane_escl::SPOOL_DIR, false)
}

/// The three answers one of these two paths can have: the one the line gave, the one the
/// install gives when the line gave nothing and the default is there to be found, and no
/// path at all — which `--client-dir=` and `--spool=` with an empty value say on purpose.
///
/// `under_own_name` is whether the default has to exist as itself. The front end is
/// installed under its own path or not at all; the spool is a directory this daemon makes on
/// its first run, so its absence proves nothing and the test is on the parent the unit
/// created. Asking the other way round is how a box with `StateDirectory=airsand` ends up
/// answering 501 for a spool it is allowed to write: measured on the box on the first
/// install of this option, where `/var/lib/airsand` was there and `scans` was not.
fn given(asked: Option<&str>, default: &str, under_own_name: bool) -> Option<std::path::PathBuf> {
    match asked {
        Some("") => None,
        Some(path) => Some(std::path::PathBuf::from(path)),
        None => {
            let default = std::path::Path::new(default);
            let looked = if under_own_name {
                default
            } else {
                default.parent().unwrap_or(default)
            };
            looked.exists().then(|| default.to_path_buf())
        }
    }
}

/// The device list, described. A device that has a live ticket keeps the model it was
/// read with and is not opened again: reading an option model takes the scanner, and a
/// scan in flight must not fail because an event arrived while it ran.
fn models_for(
    serving: &[Arc<airsane_escl::Scanner>],
    devices: &[airsane_sane::DeviceInfo],
) -> Vec<airsane_escl::Model> {
    devices
        .iter()
        .filter_map(|device| {
            serving
                .iter()
                .find(|scanner| scanner.device_name() == device.name)
                .map(|known| known.model().clone())
                .or_else(|| model_of(device))
        })
        .collect()
}

/// The devices a model list does not describe, in the order the backend reported them.
///
/// The order matters because the list is a log line's worth of names: an operator comparing it
/// against `scanimage -L` should read the same sequence.
fn awaiting(devices: &[airsane_sane::DeviceInfo], models: &[airsane_escl::Model]) -> Vec<String> {
    devices
        .iter()
        .filter(|device| !models.iter().any(|model| model.info.name == device.name))
        .map(|device| device.name.clone())
        .collect()
}

/// What to promise a device whose model could not be read.
///
/// The retry rides the device watcher, so on a box run with `--hotplug=false` — or a build with
/// no uevent socket — nothing asks again, and `SIGHUP` is not the answer either: a reload
/// re-describes the models already in hand and never opens a device. Saying so is the point. A
/// line that promises a retry this process cannot perform is the one thing an operator does
/// not want to have to discover twice.
fn owed_asking(opts: &Options) -> &'static str {
    if cfg!(unix) && opts.hotplug {
        "the device watcher asks for it again"
    } else {
        "only starting the daemon asks for it again"
    }
}

/// Read each device's option model once, then hand the descriptions to the HTTP
/// layer and release every handle. Upstream keeps a session open per scanner;
/// the worker-thread design in M3/M4 is what makes that safe here.
///
/// The listener outlives every reload, and the scanner list does not. That ordering is
/// the whole of M7: an address change, a `SIGHUP`, or a printer that was unplugged and
/// came back are all answered by replacing what is served, never by putting the process
/// that answers the LAN through the teardown the C++ daemon dies during.
fn serve(opts: &Options, own: &Own, files: &Files, devices: Vec<airsane_sane::DeviceInfo>) -> i32 {
    let models = models_for(&[], &devices);
    let owed = awaiting(&devices, &models);
    // An occupied scanner is the backend reporting a device this daemon cannot yet describe,
    // which is a state and not a fault: the port opens, the name waits, and the look that reads
    // the model serves it. `exit 1` here is what took `:8090` down for the length of a wedged
    // `scanimage` on 2026-12-27 — the daemon died and `StartLimitBurst` kept it dead.
    for name in &owed {
        logln!(
            "{name}: no usable option model yet; {}",
            owed_asking(opts)
        );
    }
    if devices.is_empty() {
        logln!(
            "the backend reports no scanner; serving the port anyway so the \
             address, the page and every other device stay reachable"
        );
    }
    let mut built = config(opts, own, files);
    // The retention is printed because a flag that parses without reaching the spool looks,
    // from `cmdline`, exactly like a flag that works. On 2026-12-28 `--keep-days=0` was on the
    // command line of pid 27403 while the spool still held the default month, and the first
    // sweep after a migration deleted 25 of the 26 files it had just been given.
    logln!(
        "spool keeps {} MB and scans newer than {}",
        built.keep.max_bytes / (1024 * 1024),
        if built.keep.max_age.is_zero() {
            "any age".to_string()
        } else {
            format!("{} days", built.keep.max_age.as_secs() / 86_400)
        },
    );
    let (server, skipped) = airsane_escl::Server::new(&built, models);
    for reason in &skipped {
        logln!("skipping {reason}");
    }
    let server = Arc::new(server);
    // Before the watcher starts: a thread that asks whether anything is owed has to be
    // answered, or a device that arrives as busy at start stays busy for the life of the
    // process.
    server.set_waiting(&owed);
    // Bound once, before the first client is answered, and rebound only if the
    // operator changed the port. Every address the box has is served from it, including
    // one that appears after a router reboot, which is what makes the address churn a
    // non-event here.
    let mut listener = match airsane_escl::server::bind(built.port) {
        Ok(listener) => listener,
        Err(e) => {
            logln!("cannot serve on :{}: {e}", built.port);
            return 1;
        }
    };
    // Announced before the first request and updated by the diff of each re-detection,
    // so a record never points at a scanner that has left.
    let publisher = Arc::new(Publisher::new(
        opts.mdns_announce
            .then(|| announce(&server.services()))
            .flatten(),
    ));
    // A signal only sets a flag; this is the thread that waits for it. The mask was taken
    // at the top of `main`, since by now a worker and the publisher exist, and a thread
    // that does not block the signal is a thread that can take it as a killing.
    signals::watch(Arc::clone(&server));
    watch_devices(&server, &publisher, opts);
    // The same quiet window as the device watcher, and started without its flag: an
    // address moving has nothing to do with a cable, and a box run with
    // `--hotplug=false` still has a router that can reboot.
    addresses::watch(
        Arc::clone(&server),
        std::time::Duration::from_secs(opts.reload_delay as u64),
    );
    settler::watch(Arc::clone(&server));
    let code = loop {
        match server.serve(&listener) {
            Ok(airsane_escl::Stop::Exit) => break 0,
            Ok(airsane_escl::Stop::Reload) => {
                // Taken before anything can `continue`: a reason left standing would be
                // read out against the next reload, which is a different thing asked for.
                let reason = server.take_reload_reason();
                let Some(files) = reread(opts) else {
                    continue;
                };
                let fresh = config(opts, own, &files);
                if fresh.port != built.port {
                    // A port the operator moved is not an address the box moved: this
                    // one is asked for, and so it is the one case that rebinds.
                    match airsane_escl::server::bind(fresh.port) {
                        Ok(next) => {
                            listener = next;
                            built = fresh;
                        }
                        Err(e) => {
                            logln!(
                                "cannot move to :{new}: {e}; staying on :{}",
                                built.port,
                                new = fresh.port
                            );
                            continue;
                        }
                    }
                } else {
                    built = fresh;
                }
                server.set_config(&built);
                // The files were the point, and each scanner is described from them
                // again — from the models already read, because the scanner has not
                // changed and asking it again would take the device off whoever is
                // using it.
                apply(&publisher, &server.revise());
                // A signal that leaves nothing in the journal cannot be told apart from
                // one that was ignored, which is the first thing an operator reaching for
                // a reload has to be able to rule out.
                logln!(
                    "re-read the configuration ({}); {} scanner(s) served on :{}",
                    reason.what(),
                    server.scanners().len(),
                    built.port
                );
            }
            Err(e) => {
                logln!("the accept loop failed: {e}");
                break 1;
            }
        }
    };
    // Withdrawing is what leaving does: the publisher's Drop takes the records with it.
    drop(publisher);
    code
}

/// What a re-detection needs, taken out of the command line so the thread that runs it
/// owns it rather than borrows a `main` that has returned.
#[cfg(any(target_os = "linux", target_os = "macos"))]
struct Watch {
    opts: Options,
    /// How long the events have to have stopped for before the list is asked again:
    /// `--reload-delay`, which upstream reaches for with the same intent and then spends
    /// on a thread that is asleep during the rebuild. Zero is honoured as "as soon as the
    /// feed is empty"; the minimum gap in `watch_for_changes` is what keeps a storm down.
    quiet: std::time::Duration,
}

/// The shared publisher, so a re-detection can withdraw and announce without the
/// accept loop's help.
type Publisher = std::sync::Mutex<Option<Box<dyn airsane_mdns::Publisher>>>;

/// Start the thread that re-detects, or say why there is none.
///
/// Detached on purpose. It holds the server, sleeps a quarter-second between looks, and
/// cleans up nothing, so there is nothing to wait for: it reads the same flag the accept
/// loop returns on, and the process that ends here ends with it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn watch_devices(server: &Arc<airsane_escl::Server>, publisher: &Arc<Publisher>, opts: &Options) {
    if !opts.hotplug {
        return;
    }
    let watch = Watch {
        opts: opts.clone(),
        quiet: std::time::Duration::from_secs(opts.reload_delay as u64),
    };
    let server = Arc::clone(server);
    let publisher = Arc::clone(publisher);
    // Told before the thread starts, because a refusal that arrives in the first
    // quarter-second is allowed to promise the re-detection it is about to get.
    server.set_watching();
    std::thread::spawn(move || watch_for_changes(server, watch, publisher));
}

/// Non-Linux, non-macOS platforms currently serve the list taken at start.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn watch_devices(
    _server: &Arc<airsane_escl::Server>,
    _publisher: &Arc<Publisher>,
    _opts: &Options,
) {
    if _opts.given.iter().any(|given| given == "hotplug") {
        logln!(
            "warning: --hotplug needs the kernel's uevent socket; this build \
             serves the scanners found at start until it is started again"
        );
    }
}

/// Ask the backend what it has, whenever something moved.
///
/// Three things bound what this costs, and all three are the difference between this and
/// the daemon that dies of the same events:
///
/// * The kernel's feed is drained before it is acted on, so a burst of a dozen events is
///   one look rather than twelve, and the quiet window afterwards is a sleep that blocks
///   nothing.
/// * A look is a *child*: an event is a reason to ask the backend, never a reason for the
///   process answering the LAN to load it.
/// * The list only changes when the names the backend reports change. A spurious event —
///   and there are dozens a day, for hubs, webcams and the printer's own interfaces —
///   costs one probe and no announcement.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn watch_for_changes(server: Arc<airsane_escl::Server>, want: Watch, publisher: Arc<Publisher>) {
    let (mut watcher, kind, note) = airsane_sane::uevent::Watcher::open();
    if let Some(note) = note {
        logln!("warning: {note}");
    }
    logln!(
        "watching for devices ({})",
        match kind {
            airsane_sane::uevent::Kind::Kernel => "kernel uevents",
            airsane_sane::uevent::Kind::Sysfs => "sysfs, polled",
            airsane_sane::uevent::Kind::Native => "IOKit USB notifications",
            airsane_sane::uevent::Kind::Polling => "SANE device-list polling",
        }
    );
    let woken = server.probe_now();
    // The names the last look produced, which is what a new event is compared against.
    // Kept even for a device whose model could not be read: otherwise a wedged backend
    // is re-opened by every event, for thirty seconds at a time.
    let mut seen: Vec<String> = server
        .scanners()
        .iter()
        .map(|s| s.device_name().to_string())
        .collect();
    // `ignore.conf` again on every look, and the last one that read kept when it does
    // not: a file that becomes unreadable mid-run must not turn the other daemon's
    // devices into ours.
    let mut ignored = IgnoreList::load(&want.opts.ignore_list).unwrap_or_else(|_| IgnoreList::empty());
    let tick = std::time::Duration::from_millis(250);
    let mut pending = false;
    let mut last = std::time::Instant::now() - want.quiet;
    // A model still owed is a reason to look with no event to answer, and on its own clock:
    // the first wait is short because the common case is a device being handed back over
    // seconds, and it doubles from there because the other case is a scanner that is switched
    // off for the evening and every look is a process that maps libsane and asks it.
    let mut owed = std::time::Duration::from_secs(5);
    let mut asked = std::time::Instant::now();
    let mut source = kind;
    loop {
        if server.stopping() {
            return;
        }
        std::thread::sleep(tick);
        // Said once, because a fallback nobody mentions looks like a watcher that simply
        // stopped noticing. The difference is only how often the tree is asked.
        if watcher.kind() != source {
            source = watcher.kind();
            logln!(
                "device watcher changed to {}",
                match source {
                    airsane_sane::uevent::Kind::Kernel => "kernel uevents",
                    airsane_sane::uevent::Kind::Sysfs => "sysfs polling",
                    airsane_sane::uevent::Kind::Native => "IOKit USB notifications",
                    airsane_sane::uevent::Kind::Polling => "SANE device-list polling",
                }
            );
        }
        if watcher.peek() || woken.swap(false, std::sync::atomic::Ordering::SeqCst) {
            pending = true;
        } else if server.has_waiting() && asked.elapsed() >= owed {
            pending = true;
        } else if !pending {
            continue;
        }
        // Wait out the burst. Nothing else in the daemon sleeps for this, because nothing
        // else has to: the socket is nonblocking and the accept loop is not involved.
        let mut quiet = std::time::Instant::now();
        while quiet.elapsed() < want.quiet {
            std::thread::sleep(tick);
            if watcher.peek() || woken.swap(false, std::sync::atomic::Ordering::SeqCst) {
                quiet = std::time::Instant::now();
            }
        }
        // A second floor under the debounce, so thirteen seconds of events is one reload
        // rather than eight. The look is deferred, not dropped: `pending` stays set.
        if last.elapsed() < std::time::Duration::from_secs(5) {
            continue;
        }
        last = std::time::Instant::now();
        pending = false;
        look(&server, &want, &publisher, &mut seen, &mut ignored);
        asked = std::time::Instant::now();
        owed = if server.has_waiting() {
            (owed * 2).min(std::time::Duration::from_secs(60))
        } else {
            std::time::Duration::from_secs(5)
        };
    }
}

/// One look at the backend, and the announcement that follows from it.
#[cfg(any(target_os = "linux", target_os = "macos"))]
fn look(
    server: &Arc<airsane_escl::Server>,
    want: &Watch,
    publisher: &Arc<Publisher>,
    seen: &mut Vec<String>,
    ignored: &mut IgnoreList,
) {
    let airsane_sane::Probe {
        version,
        reason,
        devices,
    } = match airsane_sane::probe(want.opts.local_scanners_only) {
        Ok(probe) => probe,
        Err(e) => {
            logln!("the probe child did not answer: {e}; keeping the scanners");
            return;
        }
    };
    // A backend that cannot be asked is not a backend with nothing attached. Withdrawing
    // every scanner because one probe child timed out — which is what a wedged ESCI2
    // channel causes — would take a working house offline over a device that is merely
    // slow, and the phone that was mid-scan would be the one to notice.
    let (Some(version), None) = (version, reason) else {
        logln!("the backend did not answer; keeping the scanners on the list");
        return;
    };
    match IgnoreList::load(&want.opts.ignore_list) {
        Ok(fresh) => *ignored = fresh,
        Err(e) => logln!(
            "warning: cannot read {}: {e}; using the rules already read",
            want.opts.ignore_list.display()
        ),
    }
    let devices: Vec<airsane_sane::DeviceInfo> = devices
        .into_iter()
        .filter(|device| !ignored.is_ignored(&device.name))
        .collect();
    let names: Vec<String> = devices.iter().map(|d| d.name.clone()).collect();
    if names == *seen && !server.has_stale() && !server.has_waiting() {
        // The event was about something else — a hub, an interface, a webcam. Nothing
        // this daemon serves has changed, so nothing it announces moves. A name still
        // owed a model is the exception: the list is unchanged precisely because the
        // device is there and somebody else is holding it.
        return;
    }
    logln!(
        "{version} now reports {} device(s): {}",
        names.len(),
        if names.is_empty() { "none".to_string() } else { names.join(" ") }
    );
    let models = models_for(&server.scanners(), &devices);
    *seen = names;
    // Which names this look still cannot describe, and which it therefore stopped owing.
    // A name that leaves the list because the backend no longer reports it is withdrawn by
    // the swap below and says so there; only one that came with a model is worth the
    // sentence that the scanner is now served.
    let owed = awaiting(&devices, &models);
    for name in server.set_waiting(&owed) {
        if models.iter().any(|model| model.info.name == name) {
            logln!("{name}: the option model is in, and the scanner is served");
        }
    }
    apply(publisher, &server.swap(models));
}

/// Tell discovery what the swap changed, and nothing more.
///
/// Withdrawn before the rest is published, because the case that matters is one scanner
/// whose name is unchanged and whose device moved: withdrawing and republishing the same
/// record would be a phone seeing its scanner leave and come back for no reason.
fn apply(publisher: &Arc<Publisher>, swap: &airsane_escl::Swap) {
    for reason in &swap.skipped {
        logln!("skipping {reason}");
    }
    for device in &swap.released {
        logln!("{device}: no longer served, its tickets are released");
    }
    let mut guard = publisher.lock().unwrap_or_else(|e| e.into_inner());
    let Some(publisher) = guard.as_mut() else {
        // Not announcing, which is a choice the operator made and not a failure, so it
        // is not said again on every event.
        return;
    };
    for instance in &swap.withdraw {
        if let Err(e) = publisher.withdraw(instance) {
            logln!("cannot withdraw {instance}: {e}");
        }
    }
    for service in &swap.publish {
        if let Err(e) = publisher.publish(service.clone()) {
            logln!("cannot announce {}: {e}", service.instance);
        }
    }
}

/// Put the scanners on the LAN's discovery records, or say once why not.
///
/// Returning `None` is a supported outcome: a box without avahi, or with
/// avahi-daemon stopped, still serves every URL the scanners have, and Windows
/// can be pointed at `http://host:8091/eSCL` by hand. What must not happen is
/// discovery deciding whether the daemon starts.
#[cfg(target_os = "linux")]
fn announce(services: &[airsane_mdns::Service]) -> Option<Box<dyn airsane_mdns::Publisher>> {
    let mut publisher: Box<dyn airsane_mdns::Publisher> =
        match airsane_mdns::AvahiPublisher::new() {
            Ok(publisher) => Box::new(publisher),
            Err(why) => {
                logln!("{why}");
                return None;
            }
        };
    for service in services {
        if let Err(e) = publisher.publish(service.clone()) {
            logln!("cannot announce {}: {e}", service.instance);
        }
    }
    Some(publisher)
}

#[cfg(target_os = "macos")]
fn announce(services: &[airsane_mdns::Service]) -> Option<Box<dyn airsane_mdns::Publisher>> {
    let mut publisher: Box<dyn airsane_mdns::Publisher> =
        match airsane_mdns::BonjourPublisher::new() {
            Ok(publisher) => Box::new(publisher),
            Err(why) => {
                logln!("{why}");
                return None;
            }
        };
    for service in services {
        if let Err(e) = publisher.publish(service.clone()) {
            logln!("cannot announce {}: {e}", service.instance);
        }
    }
    Some(publisher)
}

/// Windows has no avahi to announce through, so nothing is published and nothing is
/// missed: every eSCL URL is served the same, and the scanner is added by its address.
#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn announce(_services: &[airsane_mdns::Service]) -> Option<Box<dyn airsane_mdns::Publisher>> {
    None
}

/// The announcement, printed instead of sent, in the shape `avahi-browse -p -r`
/// prints the record it resolves. This is how the TXT records are compared against
/// the live daemon's without putting a second `_uscan` on the network for every
/// phone in the house to find.
fn mdns_dump(
    opts: &Options,
    own: &Own,
    files: &Files,
    devices: Vec<airsane_sane::DeviceInfo>,
) -> i32 {
    let models = models_for(&[], &devices);
    if models.is_empty() {
        eprintln!("airsand: no scanners to advertise");
        return 1;
    }
    let config = config(opts, own, files);
    let (server, _) = airsane_escl::Server::new(&config, models);
    for service in server.services().iter() {
        let txt = airsane_mdns::txt_pairs(service)
            .map(|(k, v)| format!("\"{k}={v}\""))
            .collect::<Vec<_>>()
            .join(" ");
        println!("{} ; {}", service.instance, service.service_type());
        println!("   port = [{}]", service.port);
        println!("   txt = [{txt}]");
    }
    0
}

/// `airsand --sane-child=DEVICE`: this process, and no other, holds `device`.
#[cfg(unix)]
fn sane_child(device: &str) -> i32 {
    airsane_sane::child_main(device)
}

#[cfg(not(unix))]
fn sane_child(_device: &str) -> i32 {
    eprintln!("airsand: serving a scanner from another process needs a unix descriptor handoff");
    2
}

fn model_of(device: &airsane_sane::DeviceInfo) -> Option<airsane_escl::Model> {
    let worker = match airsane_sane::open(&device.name) {
        Ok(worker) => worker,
        Err(e) => {
            logln!("cannot open {}: {e}", device.name);
            return None;
        }
    };
    let options = match worker.options() {
        Ok(options) => options,
        Err(e) => {
            logln!("cannot read the options of {}: {e}", device.name);
            worker.shutdown();
            return None;
        }
    };
    // The geometry of a `PIXEL`-unit backend is scaled by the resolution in
    // effect, which the descriptors alone do not say — and the resolution is not
    // the only current value the descriptors do not carry. The front end's per
    // feature `default` is what the backend has *now*: gamma 2.2, threshold 128,
    // the whole glass in `br-x`/`br-y`. Read only the resolution and every one of
    // those answers the bottom of its range instead, which is a different scan.
    //
    // One round trip per option, over the socket to the process that holds the
    // device, at reload time only; a `get` is the backend's own cached descriptor,
    // not USB traffic.
    let mut values = Vec::new();
    for option in options
        .iter()
        .filter(|o| o.kind != airsane_sane::Kind::Group && o.active())
    {
        if let Ok(value) = worker.get(&option.name) {
            values.push((option.name.clone(), value));
        }
    }
    worker.shutdown();
    Some(airsane_escl::Model::new(device.clone(), options).with_values(values))
}

/// The `--list` output, from the devices the probe child reported. Asking again
/// here would mean a second backend process for no reason.
fn list(backend: &str, devices: Vec<airsane_sane::DeviceInfo>) -> i32 {
    // Same shape as `scanimage -L` so the two can be compared directly.
    for d in &devices {
        println!(
            "device `{}' is a {} {} {}",
            d.name, d.vendor, d.model, d.stype
        );
    }
    if devices.is_empty() {
        eprintln!("airsand: backend {backend} reported no scanners");
    }
    0
}

fn dump_options(device: &str) -> i32 {
    let worker = match airsane_sane::open(device) {
        Ok(worker) => worker,
        Err(e) => {
            eprintln!("airsand: cannot open {device}: {e}");
            return 1;
        }
    };
    let options = match worker.options() {
        Ok(options) => options,
        Err(e) => {
            eprintln!("airsand: cannot read the option model of {device}: {e}");
            worker.shutdown();
            return 1;
        }
    };
    // Built from the descriptors rather than from a `sane_get_option_descriptors`
    // walk inside the process, so a backend that segfaults on a name it cannot
    // parse costs a child here. epsonscan2 does exactly that.
    let text = airsane_sane::help_text(&worker.name(), &options, |name| match worker.get(name) {
        Ok(value) => value.display(),
        Err(e) => format!("<{e}>"),
    });
    print!("{text}");
    worker.shutdown();
    0
}

/// One small frame, end to end, through the same handle the daemon uses: this is
/// the path the C++ daemon gets wrong, so it has to be runnable against the
/// hardware, and a backend that dies on the way has to leave this process alone.
fn test_scan(device: &str) -> i32 {
    let worker = match airsane_sane::open(device) {
        Ok(worker) => worker,
        Err(e) => {
            eprintln!("airsand: cannot open {device}: {e}");
            return 1;
        }
    };

    let options = match worker.options() {
        Ok(options) => options,
        Err(e) => {
            eprintln!("airsand: cannot read the option model: {e}");
            worker.shutdown();
            return 1;
        }
    };

    // Grey at a low resolution from the smallest corner of the glass: the point
    // is to exercise the read loop, not to burn the lamp.
    if let Some(mode) = options.iter().find(|o| o.name == "mode" && o.settable()) {
        if let Constraint::Strings(values) = &mode.constraint {
            let grey = values
                .iter()
                .find(|v| v.to_ascii_lowercase().contains("gray"))
                .or_else(|| values.first());
            if let Some(value) = grey {
                note(worker.set("mode", Value::Str(value.clone())), "mode");
            }
        }
    }
    if let Some(resolution) = options
        .iter()
        .find(|o| o.name == "resolution" && o.settable())
    {
        if let Constraint::Range { min, max, quant } = &resolution.constraint {
            let (min, max) = (min.as_f64().unwrap_or(0.0), max.as_f64().unwrap_or(0.0));
            let step = quant
                .as_ref()
                .and_then(|q| q.as_f64())
                .unwrap_or(1.0)
                .max(1.0);
            let want = (min + step * ((100.0 - min) / step).floor()).clamp(min, max) as i32;
            note(worker.set("resolution", Value::Int(want)), "resolution");
        }
    }

    // A set that reloads the model invalidates `options`, so geometry is looked
    // up from a fresh read.
    let options = worker.options().unwrap_or_default();
    for (name, mm) in [("tl-x", 0.0), ("tl-y", 0.0), ("br-x", 25.0), ("br-y", 25.0)] {
        if options
            .iter()
            .any(|o| o.name == name && o.kind == airsane_sane::Kind::Fixed && o.settable())
        {
            note(worker.set(name, Value::Fixed(mm)), name);
        }
    }

    let params = match worker.start_scan() {
        Ok(params) => params,
        Err(e) => {
            eprintln!("airsand: sane_start failed: {e}");
            worker.shutdown();
            return 1;
        }
    };
    let frame = airsane_sane::Frame::from_raw(params.format);
    eprintln!(
        "params: {}x{} px, {} bytes/line, depth {}, frame {}",
        params.pixels_per_line,
        params.lines,
        params.bytes_per_line,
        params.depth,
        frame.text()
    );
    if frame.channels() != 1 {
        eprintln!(
            "airsand: this test writes a greymap; refusing a {} frame",
            frame.text()
        );
        worker.shutdown();
        return 1;
    }

    // P5 greymap on stdout, the way `scanimage --format=pnm' writes one, so the
    // two can be compared byte for byte. Diagnostics go to stderr.
    let mut out = std::io::BufWriter::new(std::io::stdout());
    let header = pnm_header(params.pixels_per_line, params.lines);
    if write!(out, "{header}").is_err() {
        eprintln!("airsand: cannot write to stdout");
        worker.shutdown();
        return 1;
    }

    let started = std::time::Instant::now();
    let mut total = 0usize;
    let mut reads = 0usize;
    let limit = 64 * 1024 * 1024;
    let code = loop {
        match worker.read(64 * 1024) {
            Ok((data, status)) => {
                total += data.len();
                reads += 1;
                if out.write_all(&data).is_err() {
                    eprintln!("airsand: cannot write the frame");
                    break 1;
                }
                if status == SANE_STATUS_EOF {
                    break 0;
                }
                if total > limit {
                    eprintln!("airsand: backend sent over {limit} bytes without EOF");
                    worker.request_cancel();
                    break 1;
                }
            }
            Err(e) => {
                eprintln!("airsand: read failed after {total} bytes: {e}");
                break 1;
            }
        }
    };
    let _ = out.flush();
    eprintln!(
        "read {total} bytes in {reads} calls in {:?} (worker alive: {})",
        started.elapsed(),
        worker.is_alive()
    );
    worker.shutdown();
    if worker.is_alive() {
        eprintln!("airsand: worker thread still running after shutdown");
        return 1;
    }
    code
}

/// The greymap header `scanimage --format=pnm' writes, so the two outputs line
/// up byte for byte.
fn pnm_header(width: i32, height: i32) -> String {
    format!("P5\n# SANE data follows\n{width} {height}\n255\n")
}

/// Reports a failed option set. Generic over the value the backend answers with,
/// which is the `SANE_Info` word rather than nothing.
fn note<T>(result: Result<T, airsane_sane::SaneError>, name: &str) {
    if let Err(e) = result {
        eprintln!("airsand: cannot set {name}: {e}");
    }
}

#[cfg(test)]
mod tests {
    use super::{cli, keep_policy, runtime_defaults, Own};

    #[test]
    #[cfg(target_os = "macos")]
    fn macos_defaults_to_standalone_port_and_dns_sd() {
        let defaults = runtime_defaults();
        assert_eq!(defaults.listen_port, cli::Defaults::UPSTREAM.listen_port);
        assert!(defaults.mdns_announce);
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn linux_defaults_remain_side_by_side_with_the_cpp_daemon() {
        let defaults = runtime_defaults();
        assert_eq!(defaults.listen_port, airsane_escl::SIDE_BY_SIDE_PORT);
        assert!(!defaults.mdns_announce);
    }

    fn argv(list: &[&str]) -> Vec<String> {
        list.iter().map(|a| (*a).to_string()).collect()
    }

    /// The split has to leave the other daemon's interface untouched: a flag eaten
    /// here is a flag its parser never sees, and one that leaks through is an
    /// "unknown option" for something that is ours.
    #[test]
    fn ours_come_off_before_the_config_reader() {
        let (own, rest) = Own::split(&argv(&[
            "--list",
            "--dump-options=epson2:USB:1",
            "--listen-port=8091",
            "--sane-child=genesys:USB:2",
            "--mdns-announce=false",
        ]));
        assert!(own.list);
        assert_eq!(own.dump_options.as_deref(), Some("epson2:USB:1"));
        assert_eq!(own.sane_child.as_deref(), Some("genesys:USB:2"));
        assert_eq!(rest, argv(&["--listen-port=8091", "--mdns-announce=false"]));

        // Which is the whole line between them: what is left is exactly what that
        // parser accepts.
        let opts = cli::parse(&rest, cli::Defaults::UPSTREAM).expect("upstream's flags");
        assert_eq!(opts.listen_port, 8091);
        assert!(!opts.mdns_announce);
    }

    /// A value-form flag given without its value, and a bare one given a value, are
    /// both somebody's problem, and the config reader is the one with the words for
    /// it. Ours must not swallow either.
    #[test]
    fn a_misshapen_option_is_the_parser_s_to_report() {
        let (own, rest) = Own::split(&argv(&["--list=x"]));
        assert!(!own.list);
        assert!(cli::parse(&rest, cli::Defaults::UPSTREAM).is_err());

        let (own, rest) = Own::split(&argv(&["--icon"]));
        assert!(own.icon.is_none());
        assert!(cli::parse(&rest, cli::Defaults::UPSTREAM).is_err());
    }

    /// The retention knobs are the only ones whose meaning is a number the daemon does not use as
    /// given: `--keep-days=0` is "no age rule", not "keep nothing", because that is how
    /// `spool::Keep` already reads a zero, and the archive migrated off the old stack is the case
    /// that needs it said out loud.
    #[test]
    fn retention_is_given_in_days_and_megabytes() {
        let (own, rest) = Own::split(&argv(&["--keep-days=0", "--keep-mb=2048"]));
        assert!(rest.is_empty(), "{rest:?}");
        let keep = keep_policy(&own);
        assert_eq!(keep.max_age, std::time::Duration::ZERO);
        assert_eq!(keep.max_bytes, 2048 * 1024 * 1024);

        // Saying nothing leaves the box everybody is running: a month, half a gigabyte.
        let (own, _) = Own::split(&argv(&[]));
        let keep = keep_policy(&own);
        assert_eq!(keep.max_age, std::time::Duration::from_secs(30 * 86_400));
        assert_eq!(keep.max_bytes, 512 * 1024 * 1024);

        // A day count that is not a number is the config reader's complaint, not a swallow.
        let (own, rest) = Own::split(&argv(&["--keep-days=seven"]));
        assert!(own.keep_days.is_none());
        assert!(cli::parse(&rest, cli::Defaults::UPSTREAM).is_err());
    }

    #[test]
    fn greymap_header_has_no_trailing_gap() {
        assert_eq!(super::pnm_header(98, 98), "P5\n# SANE data follows\n98 98\n255\n");
        assert_eq!(super::pnm_header(98, 98).len(), 33);
    }

    /// A device the backend reports and this daemon could not open is owed a model; a device
    /// that is not in the list at all is not (the swap withdraws it, which is a different
    /// sentence). The order is the backend's, because the list ends up in the journal beside
    /// `scanimage -L`.
    #[test]
    fn only_a_reported_device_without_a_model_owes_one() {
        let device = |name: &str| airsane_sane::DeviceInfo {
            name: name.into(),
            vendor: "EPSON".into(),
            model: "L3210 Series".into(),
            stype: "flatbed scanner".into(),
        };
        let described = |name: &str| airsane_escl::Model::new(device(name), Vec::new());
        let devices = [device("usb:1"), device("usb:2"), device("usb:3")];

        assert_eq!(
            super::awaiting(&devices, &[described("usb:3"), described("usb:1")]),
            vec!["usb:2".to_string()]
        );
        assert_eq!(
            super::awaiting(&devices, &[]),
            vec!["usb:1".to_string(), "usb:2".to_string(), "usb:3".to_string()],
            "the incident's shape: every reported device is held, and none of them is gone"
        );
        assert!(super::awaiting(&[], &[]).is_empty());
    }

    /// Nothing re-reads a model without the watcher, and `SIGHUP` is not the exception: a
    /// reload re-describes the models in hand. The line a person reads has to say which of the
    /// two situations they are in.
    #[test]
    fn the_wording_about_a_model_promises_only_what_the_build_does() {
        let argv = |list: &[&str]| list.iter().map(|a| (*a).to_string()).collect::<Vec<_>>();
        let unwatched = cli::parse(&argv(&["--hotplug=false"]), cli::Defaults::UPSTREAM)
            .expect("--hotplug=false");
        assert_eq!(
            super::owed_asking(&unwatched),
            "only starting the daemon asks for it again"
        );

        let watched = cli::parse(&argv(&[]), cli::Defaults::UPSTREAM).expect("the defaults");
        assert!(watched.hotplug, "the watcher is on unless the line turns it off");
        if cfg!(unix) {
            assert_eq!(super::owed_asking(&watched), "the device watcher asks for it again");
        } else {
            // A build with no uevent socket cannot ask, however the flag reads.
            assert_eq!(super::owed_asking(&watched), super::owed_asking(&unwatched));
        }
    }
}

