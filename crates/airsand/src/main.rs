//! airsand — AirSane-compatible eSCL/AirScan scanner daemon.
//!
//! M1 skeleton: backend detection, device listing, the option model and a
//! one-frame scan test. HTTP/eSCL and mDNS land in M2-M5.

use airsane_sane::sys::SANE_STATUS_EOF;
use airsane_sane::{Constraint, SaneWorker, Value};
use std::io::Write;

const USAGE: &str = "\
usage: airsand [OPTIONS]

  --list                  print detected scanners, the way `scanimage -L' does
  --dump-options=DEVICE   print every option the backend exposes for DEVICE
  --test-scan=DEVICE      open DEVICE, scan one small frame, report the read loop
  --all-devices           include network (`net:') devices in --list
  --listen-port=PORT      port to serve eSCL on (C++ default: 8090)
";

#[derive(Debug)]
struct Args {
    list: bool,
    dump_options: Option<String>,
    test_scan: Option<String>,
    all_devices: bool,
    listen_port: u16,
}

impl Args {
    /// AirSane spells its options `--name=value`, which a derive-based argument
    /// parser cannot express; M6 replaces this with the full config reader.
    fn parse(argv: &[String]) -> Result<Args, String> {
        let mut args = Args {
            list: false,
            dump_options: None,
            test_scan: None,
            all_devices: false,
            listen_port: 8090,
        };
        for arg in argv {
            let Some((name, value)) = arg.split_once('=') else {
                match arg.as_str() {
                    "--list" => args.list = true,
                    "--all-devices" => args.all_devices = true,
                    "--help" | "-h" => return Err(String::new()),
                    other => return Err(format!("unknown option: {other}")),
                }
                continue;
            };
            match name {
                "--dump-options" => args.dump_options = Some(value.to_string()),
                "--test-scan" => args.test_scan = Some(value.to_string()),
                "--listen-port" => {
                    args.listen_port = value
                        .parse()
                        .map_err(|_| format!("not a port number: {value}"))?
                }
                other => return Err(format!("unknown option: {other}")),
            }
        }
        Ok(args)
    }
}

fn main() {
    let argv: Vec<String> = std::env::args().skip(1).collect();
    let args = match Args::parse(&argv) {
        Ok(args) => args,
        Err(err) => {
            if !err.is_empty() {
                eprintln!("airsand: {err}");
            }
            eprint!("{USAGE}");
            std::process::exit(2);
        }
    };

    let Some(backend) = airsane_sane::version() else {
        eprintln!("airsand: {}", airsane_sane::backend_error().unwrap());
        std::process::exit(1);
    };

    let code = if args.list {
        list(backend, !args.all_devices)
    } else if let Some(device) = &args.dump_options {
        dump_options(device)
    } else if let Some(device) = &args.test_scan {
        test_scan(device)
    } else {
        eprintln!(
            "airsand: backend {backend}, port {}, but the HTTP server is not \
             implemented yet (milestone M2)",
            args.listen_port
        );
        2
    };
    std::process::exit(code);
}

fn list(backend: &str, local_only: bool) -> i32 {
    match airsane_sane::enumerate(local_only) {
        Ok(devices) => {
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
        Err(status) => {
            eprintln!(
                "airsand: {} ({})",
                airsane_sane::status_text(status),
                backend
            );
            1
        }
    }
}

fn dump_options(device: &str) -> i32 {
    match SaneWorker::start(device) {
        Ok(worker) => {
            print!("{}", worker.help().unwrap_or_default());
            worker.shutdown();
            0
        }
        Err(e) => {
            eprintln!("airsand: cannot open {device}: {e}");
            1
        }
    }
}

/// One small frame, end to end. This is the path the C++ daemon gets wrong, so
/// it has to be runnable against the hardware, not only against the stub.
fn test_scan(device: &str) -> i32 {
    let worker = match SaneWorker::start(device) {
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

#[cfg(test)]
mod tests {
    use super::pnm_header;

    #[test]
    fn greymap_header_has_no_trailing_gap() {
        assert_eq!(pnm_header(98, 98), "P5\n# SANE data follows\n98 98\n255\n");
        assert_eq!(pnm_header(98, 98).len(), 33);
    }
}

fn note(result: Result<(), airsane_sane::SaneError>, name: &str) {
    if let Err(e) = result {
        eprintln!("airsand: cannot set {name}: {e}");
    }
}
