//! airsand — AirSane-compatible eSCL/AirScan scanner daemon.
//!
//! M1 gave backend detection, device listing and the option model; M2 adds the
//! eSCL documents served over HTTP. Scanning, mDNS and the config file follow.

use airsane_sane::sys::SANE_STATUS_EOF;
use airsane_sane::{Constraint, Value};
use std::io::Write;

const USAGE: &str = "\
usage: airsand [OPTIONS]

  --list                  print detected scanners, the way `scanimage -L' does
  --dump-options=DEVICE   print every option the backend exposes for DEVICE
  --test-scan=DEVICE      open DEVICE, scan one small frame, report the read loop
  --all-devices           include network (`net:') devices in --list and --serve
  --listen-port=PORT      port to serve eSCL on (default 8091; C++ airsaned uses 8090)
  --web-interface=BOOL    advertise the admin page in ScannerCapabilities (default true)
  --icon=PATH             PNG to serve as ScannerIcon and advertise (default: none)
  --job-timeout=SECONDS   how long a ticket nobody came back for holds its scanner
                          (default 120, as upstream's)
  --mdns-announce=BOOL    publish _uscan._tcp through avahi so clients can find
                          the scanner (default false while the C++ daemon on 8090
                          owns the broadcast; two _uscan records for one scanner
                          means two entries on every phone)
  --announce-secure       publish _uscans._tcp, the TLS variant (upstream's
                          --announce-secure; no client here has ever used it)
  --mdns-dump             print the announcement each scanner would make and exit

  --sane-child=DEVICE     internal: hold DEVICE for the daemon, on stdin and stdout
  --sane-probe=SCOPE      internal: answer what the backend is and reports, on stdout

With none of --list/--dump-options/--test-scan, serve eSCL for every detected
scanner. M6 replaces these with the full `--name=value` config reader.
";

#[derive(Debug)]
struct Args {
    list: bool,
    dump_options: Option<String>,
    test_scan: Option<String>,
    sane_child: Option<String>,
    sane_probe: Option<String>,
    all_devices: bool,
    listen_port: u16,
    webinterface: bool,
    icon: Option<String>,
    job_timeout: u64,
    mdns: bool,
    mdns_secure: bool,
    mdns_dump: bool,
}

impl Args {
    /// AirSane spells its options `--name=value`, which a derive-based argument
    /// parser cannot express; M6 replaces this with the full config reader.
    fn parse(argv: &[String]) -> Result<Args, String> {
        let mut args = Args {
            list: false,
            dump_options: None,
            test_scan: None,
            sane_child: None,
            sane_probe: None,
            all_devices: false,
            // Never the C++ daemon's port: both must be answerable at once for
            // the two to be compared.
            listen_port: airsane_escl::SIDE_BY_SIDE_PORT,
            webinterface: true,
            icon: None,
            job_timeout: 120,
            mdns: false,
            mdns_secure: false,
            mdns_dump: false,
        };
        for arg in argv {
            let Some((name, value)) = arg.split_once('=') else {
                match arg.as_str() {
                    "--list" => args.list = true,
                    "--all-devices" => args.all_devices = true,
                    "--mdns-dump" => args.mdns_dump = true,
                    "--announce-secure" => args.mdns_secure = true,
                    "--help" | "-h" => return Err(String::new()),
                    other => return Err(format!("unknown option: {other}")),
                }
                continue;
            };
            match name {
                "--dump-options" => args.dump_options = Some(value.to_string()),
                "--test-scan" => args.test_scan = Some(value.to_string()),
                "--sane-child" => args.sane_child = Some(value.to_string()),
                "--sane-probe" => args.sane_probe = Some(value.to_string()),
                "--icon" => args.icon = Some(value.to_string()),
                "--web-interface" => {
                    args.webinterface = match value {
                        "true" => true,
                        "false" => false,
                        other => return Err(format!("not a boolean: {other}")),
                    }
                }
                "--mdns-announce" => {
                    args.mdns = match value {
                        "true" => true,
                        "false" => false,
                        other => return Err(format!("not a boolean: {other}")),
                    }
                }
                "--listen-port" => {
                    args.listen_port = value
                        .parse()
                        .map_err(|_| format!("not a port number: {value}"))?
                }
                "--job-timeout" => {
                    args.job_timeout = value
                        .parse()
                        .map_err(|_| format!("not a number of seconds: {value}"))?
                }
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(args)
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let mut args = match Args::parse(&argv) {
        Ok(args) => args,
        Err(err) => {
            if !err.is_empty() {
                eprintln!("airsand: {err}");
            }
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    };

    // Before anything that would load a backend: this process is about to become
    // the one that holds it, alone.
    if let Some(device) = args.sane_child.take() {
        std::process::exit(sane_child(&device));
    }
    if let Some(scope) = args.sane_probe.take() {
        std::process::exit(sane_probe(&scope));
    }

    // The one look at the backend, and it is through a child: a library that dies
    // on the way to answering must leave this process standing, because this is the
    // process that is answering the LAN.
    let airsane_sane::Probe {
        version,
        reason,
        devices,
    } = match airsane_sane::probe(!args.all_devices) {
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

    let code = if args.list {
        list(backend, devices)
    } else if let Some(device) = &args.dump_options {
        dump_options(device)
    } else if let Some(device) = &args.test_scan {
        test_scan(device)
    } else if args.mdns_dump {
        mdns_dump(&args, devices)
    } else {
        serve(&args, devices)
    };
    std::process::exit(code);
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

fn config(args: &Args) -> airsane_escl::Config {
    airsane_escl::Config {
        port: args.listen_port,
        base_path: String::new(),
        hostname: airsane_escl::hostname(),
        webinterface: args.webinterface,
        icon: match &args.icon {
            Some(path) => match std::fs::read(path) {
                Ok(png) => Some(png),
                Err(e) => {
                    eprintln!("airsand: could not read {path}: {e}");
                    None
                }
            },
            None => None,
        },
        job_timeout: std::time::Duration::from_secs(args.job_timeout),
        mdns_secure: args.mdns_secure,
    }
}

fn models_of(devices: &[airsane_sane::DeviceInfo]) -> Vec<airsane_escl::Model> {
    devices.iter().filter_map(model_of).collect()
}

/// Read each device's option model once, then hand the descriptions to the HTTP
/// layer and release every handle. Upstream keeps a session open per scanner;
/// the worker-thread design in M3/M4 is what makes that safe here.
fn serve(args: &Args, devices: Vec<airsane_sane::DeviceInfo>) -> i32 {
    let models = models_of(&devices);
    for skipped in devices.iter().filter(|d| !models.iter().any(|m| m.info.name == d.name)) {
        eprintln!("airsand: {} has no usable option model; skipping", skipped.name);
    }
    if models.is_empty() {
        eprintln!("airsand: no scanners to advertise");
        return 1;
    }
    let config = config(args);
    let (server, skipped) = airsane_escl::Server::new(&config, models);
    for reason in &skipped {
        eprintln!("airsand: skipping {reason}");
    }
    let server = std::sync::Arc::new(server);
    // Announced before the first client is answered and withdrawn when serving
    // returns, so a reload never leaves a record pointing at a closed port.
    let _publisher = args.mdns.then(|| announce(server.services()));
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
fn mdns_dump(args: &Args, devices: Vec<airsane_sane::DeviceInfo>) -> i32 {
    let models = models_of(&devices);
    if models.is_empty() {
        eprintln!("airsand: no scanners to advertise");
        return 1;
    }
    let config = config(args);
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
    use super::pnm_header;

    #[test]
    fn greymap_header_has_no_trailing_gap() {
        assert_eq!(pnm_header(98, 98), "P5\n# SANE data follows\n98 98\n255\n");
        assert_eq!(pnm_header(98, 98).len(), 33);
    }
}

