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
use airsane_sane::sys::SANE_STATUS_EOF;
use airsane_sane::{Constraint, Value};
use std::io::Write;
use std::net::IpAddr;
use std::sync::Arc;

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

  --sane-child=DEVICE     internal: hold DEVICE for the daemon, on stdin and stdout
  --sane-probe=SCOPE      internal: answer what the backend is and reports, on stdout

While the C++ daemon is in service, two of the defaults above are not this
build's: it listens on 8091 and it does not announce. `--unix-socket=` is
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
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let (own, given) = Own::split(&argv);

    // Before anything that would load a backend: this process is about to become
    // the one that holds it, alone.
    if let Some(device) = own.sane_child {
        std::process::exit(sane_child(&device));
    }
    if let Some(scope) = own.sane_probe {
        std::process::exit(sane_probe(&scope));
    }

    // Coexisting with the daemon in service, so the two defaults that would move
    // something of yours are not its own: its port, and its broadcast.
    let defaults = Defaults {
        listen_port: airsane_escl::SIDE_BY_SIDE_PORT,
        mdns_announce: false,
    };
    let opts = match cli::parse(&given, defaults) {
        Ok(opts) => opts,
        Err(failure) => {
            // Upstream's split: the complaints on stderr, the table on stdout.
            for message in &failure.messages {
                eprintln!("airsand: {message}");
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
        eprintln!("airsand: warning: {warning}");
    }
    not_yet(&opts);

    // A socket this daemon cannot bind is not something to fall back from. Asking
    // for a unix socket is asking not to be reachable over TCP, and answering that
    // with a TCP listener is the one mistake the operator did not make.
    if !opts.unix_socket.is_empty() {
        eprintln!(
            "airsand: --unix-socket={} is not supported; refusing to serve TCP \
             instead of it",
            opts.unix_socket
        );
        std::process::exit(1);
    }

    // Both files are the running daemon's, so both are read from the same paths and
    // a mistake in either is said the way that daemon would say it.
    let ignored = match IgnoreList::load(&opts.ignore_list) {
        Ok(ignored) => ignored,
        Err(e) => {
            // Not fatal, and not quiet either: the file exists to break the loop
            // between two eSCL servers, and without it the other daemon's devices
            // come back as ours.
            eprintln!(
                "airsand: warning: cannot read {}: {e}; nothing is hidden, so escl: \
                 and airscan: devices may be this box's own loop",
                opts.ignore_list.display()
            );
            IgnoreList::empty()
        }
    };
    for warning in ignored.warnings() {
        eprintln!("airsand: warning: {warning}");
    }
    let access = match AccessFile::load(&opts.access_file) {
        Ok(access) => access,
        // Upstream exits on a line it cannot use, and so does this: a rule that was
        // walked past is a door left open, and on a box with a public IPv6 prefix
        // the mistake is not one to run with.
        Err(LoadError::Unusable(reason)) => {
            eprintln!("airsand: {}: {reason}", opts.access_file.display());
            std::process::exit(1);
        }
        Err(LoadError::Io(e)) => {
            eprintln!(
                "airsand: cannot read {}: {e}; starting without it would answer \
                 everybody",
                opts.access_file.display()
            );
            std::process::exit(1);
        }
    };
    if access.allows_everyone() {
        eprintln!(
            "airsand: {} says nothing about anybody; every address is served",
            opts.access_file.display()
        );
    }

    // The third file, and the least dangerous of the three to get wrong: its keys
    // either name a device or they do not, and a device that has been renamed leaves
    // them writing to nothing. Nothing here can refuse to start on it.
    let options = match OptionsFile::load(&opts.options_file) {
        Ok(options) => options,
        Err(e) => {
            eprintln!(
                "airsand: warning: cannot read {}: {e}; every scanner keeps its \
                 backend defaults and the icon comes from --icon alone",
                opts.options_file.display()
            );
            OptionsFile::empty()
        }
    };
    for warning in options.warnings() {
        eprintln!("airsand: warning: {warning}");
    }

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
            eprintln!("airsand: could not ask the backend what it has: {e}");
            std::process::exit(1);
        }
    };
    let Some(backend) = &version else {
        eprintln!(
            "airsand: {}",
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
        let devices: Vec<airsane_sane::DeviceInfo> = devices
            .into_iter()
            .filter(|device| {
                let hidden = ignored.is_ignored(&device.name);
                if hidden {
                    eprintln!("airsand: {} is on the ignore list", device.name);
                }
                !hidden
            })
            .collect();
        // The one key of the file this build cannot honour yet, named only where it
        // is actually asked for: a scanner whose gray mode is unusable is the reason
        // the key exists, and its operator needs to know the request still goes to
        // the backend as gray.
        for device in &devices {
            let asked = format!("{} {}", device.vendor, device.model);
            if options.for_scanner(&device.name, &asked).synthesize_gray {
                eprintln!(
                    "airsand: warning: {}: synthesize-gray is not acted on; a gray \
                     scan asks this device for gray",
                    device.name
                );
            }
        }
        if own.mdns_dump {
            mdns_dump(&opts, &own, &access, &options, devices)
        } else {
            serve(&opts, &own, &access, &options, devices)
        }
    };
    std::process::exit(code);
}

/// What this build does not act on yet, said only about the options somebody
/// typed. A silently ignored option is worse than an unsupported one: the operator
//  is left believing they have a rule.
fn not_yet(opts: &Options) {
    let asked = |name: &str| opts.given.iter().any(|given| given == name);
    let warn = |text: &str| eprintln!("airsand: warning: {text}");

    if !opts.interface.is_empty() {
        warn(format!(
            "--interface={} changes nothing: this daemon binds every address, and it \
             is access.conf's `local on' that decides who is answered",
            opts.interface
        )
        .as_str());
    }
    if !opts.access_log.is_empty() {
        warn("--access-log is not implemented; refusals and errors go to stderr");
    }
    if asked("hotplug") || asked("network-hotplug") || asked("reload-delay") {
        warn("the scanner search runs once, at startup: --hotplug, --network-hotplug \
              and --reload-delay are M7");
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
        warn("--reset-option gates a button the admin page does not have; /reset \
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

fn config(
    opts: &Options,
    own: &Own,
    access: &AccessFile,
    options: &OptionsFile,
) -> airsane_escl::Config {
    let system = airsane_escl::hostname();
    // `%h` and `%H` are the name avahi-daemon publishes, which means asking it. Not
    // answering is the fallback upstream has too when the daemon is not running, and
    // it is said because the URLs a client gets back are the wrong host otherwise.
    let hostname = opts.hostname.resolve(&system, None);
    if matches!(opts.hostname, Hostname::Avahi { .. }) {
        eprintln!(
            "airsand: warning: the base url asked for avahi's name and avahi was not \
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
                    eprintln!("airsand: could not read {path}: {e}");
                    None
                }
            },
            None => None,
        },
        job_timeout: opts.job_timeout,
        mdns_secure: opts.announce_secure,
        options: options.clone(),
        gate: Some(Arc::new(Allowed(access.clone()))),
    }
}

fn models_of(devices: &[airsane_sane::DeviceInfo]) -> Vec<airsane_escl::Model> {
    devices.iter().filter_map(model_of).collect()
}

/// Read each device's option model once, then hand the descriptions to the HTTP
/// layer and release every handle. Upstream keeps a session open per scanner;
/// the worker-thread design in M3/M4 is what makes that safe here.
fn serve(
    opts: &Options,
    own: &Own,
    access: &AccessFile,
    options: &OptionsFile,
    devices: Vec<airsane_sane::DeviceInfo>,
) -> i32 {
    let models = models_of(&devices);
    for skipped in devices.iter().filter(|d| !models.iter().any(|m| m.info.name == d.name)) {
        eprintln!("airsand: {} has no usable option model; skipping", skipped.name);
    }
    if models.is_empty() {
        eprintln!("airsand: no scanners to advertise");
        return 1;
    }
    let config = config(opts, own, access, options);
    let (server, skipped) = airsane_escl::Server::new(&config, models);
    for reason in &skipped {
        eprintln!("airsand: skipping {reason}");
    }
    let server = std::sync::Arc::new(server);
    // Announced before the first client is answered and withdrawn when serving
    // returns, so a reload never leaves a record pointing at a closed port.
    let _publisher = opts.mdns_announce.then(|| announce(server.services()));
    match server.serve(config.port) {
        Ok(true) => {
            eprintln!("airsand: configuration reload requested; exiting for the supervisor");
            0
        }
        Ok(false) => 0,
        Err(e) => {
            eprintln!("airsand: cannot serve on :{}: {e}", config.port);
            1
        }
    }
}

/// Put the scanners on the LAN's discovery records, or say once why not.
///
/// Returning `None` is a supported outcome: a box without avahi, or with
/// avahi-daemon stopped, still serves every URL the scanners have, and Windows
/// can be pointed at `http://host:8091/eSCL` by hand. What must not happen is
/// discovery deciding whether the daemon starts.
fn announce(services: &[airsane_mdns::Service]) -> Option<Box<dyn airsane_mdns::Publisher>> {
    let mut publisher: Box<dyn airsane_mdns::Publisher> =
        match airsane_mdns::AvahiPublisher::new() {
            Ok(publisher) => Box::new(publisher),
            Err(why) => {
                eprintln!("airsand: {why}");
                return None;
            }
        };
    for service in services {
        if let Err(e) = publisher.publish(service.clone()) {
            eprintln!("airsand: cannot announce {}: {e}", service.instance);
        }
    }
    Some(publisher)
}

/// The announcement, printed instead of sent, in the shape `avahi-browse -p -r`
/// prints the record it resolves. This is how the TXT records are compared against
/// the live daemon's without putting a second `_uscan` on the network for every
/// phone in the house to find.
fn mdns_dump(
    opts: &Options,
    own: &Own,
    access: &AccessFile,
    options: &OptionsFile,
    devices: Vec<airsane_sane::DeviceInfo>,
) -> i32 {
    let models = models_of(&devices);
    if models.is_empty() {
        eprintln!("airsand: no scanners to advertise");
        return 1;
    }
    let config = config(opts, own, access, options);
    let (server, _) = airsane_escl::Server::new(&config, models);
    for service in server.services() {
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
            eprintln!("airsand: cannot open {}: {e}", device.name);
            return None;
        }
    };
    let options = match worker.options() {
        Ok(options) => options,
        Err(e) => {
            eprintln!("airsand: cannot read the options of {}: {e}", device.name);
            worker.shutdown();
            return None;
        }
    };
    // The geometry of a `PIXEL`-unit backend is scaled by the resolution in
    // effect, which the descriptors alone do not say.
    let values = worker
        .get("resolution")
        .ok()
        .map(|v| vec![("resolution".to_string(), v)])
        .unwrap_or_default();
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
    use super::{cli, Own};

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

    #[test]
    fn greymap_header_has_no_trailing_gap() {
        assert_eq!(super::pnm_header(98, 98), "P5\n# SANE data follows\n98 98\n255\n");
        assert_eq!(super::pnm_header(98, 98).len(), 33);
    }
}

